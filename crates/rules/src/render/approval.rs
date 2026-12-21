//! The bodies the session posts around a plan approval, as the session's scripts render them:
//! the TL;DR comment with its check (step 1 of `.mintswarm/dogfood/plan-approval/README.md` and
//! rule 11 of `.mintswarm/pipelines/agents/plan.md`), the shadow record with its Artifacts line, and the
//! approval package.
//!
//! The session's own prose, the size lines, the Package rows, the Commands section and every URL
//! are the caller's: this module fixes the order and the wording around them.
//!
//! The approval package follows the bodies the session posted rather than the README's list
//! ("The approval package"): its Confidence row gives the band, the confidence, the authority
//! triggers listed and the reason, but not the threshold, the unusable hard triggers or the
//! doubts, and its Floor row names the hit rules without their reasons. The decision record and
//! the shadow record it links carry those.
//!
//! Under plan mode `human` no floor, assessment or decision runs: the package has no Floor or
//! Confidence row, and its Mode line says a person decides. Under `dangerously-auto` its
//! Confidence row says no assessment ran.
//!
//! [`shadow_record_link`], [`decision_link`] and [`judged_decision`] read a package's Mode line
//! back: the links it carries and the decision plan approval judged. A `human` package has none.
//! [`decision_link`] is for display only: nothing locates the decision artefact by it, since the
//! plane takes the artefact's number from the record's `decision` entry
//! ([`bound`](super::decision::bound)).

use mintswarm_domain::records::{Decision, DecisionRecord, FloorRecord, LayerStatus, Verdict};

use super::comment::requires_maintainer;
use super::{AUTHORITY_TRIGGERS, bounded, code_list};
use crate::binding::digest;
use crate::command::{BindingEntry, PackageKind, binding_list};
use crate::markdown::py_strip;
use crate::plan_decision::envelope::band_name;

/// The fewest and the most bullets a usable TL;DR holds.
const TLDR_BULLETS: std::ops::RangeInclusive<usize> = 3..=6;

/// Why a plan's TL;DR is not usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TldrError {
    /// No `## TL;DR` line comes right after the title and summary line, before any other `## `
    /// heading.
    NotAfterSummary,
    /// Ignoring blank lines, the section does not hold three to six lines.
    Count,
    /// A line does not start with `- `.
    NotABullet,
    /// A line holds an odd number of backticks.
    UnpairedBacktick,
    /// A line holds `://` or `www.`.
    Url,
    /// Outside code spans, a line holds `@`, `<`, `>` or `](`.
    Markup,
    /// Outside code spans, a line holds a bare GitHub reference: `#` and a digit, or `GH-` and a
    /// digit.
    Reference,
    /// Outside code spans, a line holds a run of 40 hexadecimal characters.
    Sha,
}

impl std::fmt::Display for TldrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TldrError::NotAfterSummary => "no `## TL;DR` line follows the title and summary line",
            TldrError::Count => "the TL;DR does not hold three to six lines",
            TldrError::NotABullet => "a TL;DR line is not a `- ` bullet",
            TldrError::UnpairedBacktick => "a TL;DR line holds an unpaired backtick",
            TldrError::Url => "a TL;DR line holds a URL",
            TldrError::Markup => "a TL;DR line holds `@`, `<`, `>` or a link outside code spans",
            TldrError::Reference => "a TL;DR line holds a bare GitHub reference outside code spans",
            TldrError::Sha => "a TL;DR line holds a commit SHA outside code spans",
        })
    }
}

impl std::error::Error for TldrError {}

/// A line without its inline code spans: each pair of backticks and what lies between them
/// removed.
fn outside_spans(line: &str) -> String {
    line.split('`').step_by(2).collect()
}

fn has_reference(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let digit_at = |i: usize| chars.get(i).is_some_and(char::is_ascii_digit);
    (0..chars.len()).any(|i| {
        (chars[i] == '#' && digit_at(i + 1)) || (text_at(&chars, i, "GH-") && digit_at(i + 3))
    })
}

fn text_at(chars: &[char], at: usize, s: &str) -> bool {
    s.chars()
        .enumerate()
        .all(|(k, c)| chars.get(at + k) == Some(&c))
}

fn has_sha(text: &str) -> bool {
    let mut run = 0;
    for c in text.chars() {
        run = if c.is_ascii_hexdigit() { run + 1 } else { 0 };
        if run >= 40 {
            return true;
        }
    }
    false
}

/// The TL;DR bullets of `plan`, the non-blank lines of its section as written, or why the
/// section is not usable.
///
/// The section is the lines after the plan's first `## ` line, which must be `## TL;DR` and
/// follow only the `# ` title and one summary line, up to the next line starting with `## `.
/// Ignoring blank lines it holds three to six lines, each a `- ` bullet with an even number of
/// backticks and no URL (`://` or `www.`); outside its code spans no line holds `@`, `<`, `>`,
/// `](`, a bare GitHub reference (`#N`, `owner/repo#N`, `GH-N`) or a run of 40 hexadecimal
/// characters. Nothing is dropped or repaired. A leading frontmatter block is skipped first.
pub fn tldr(plan: &str) -> Result<Vec<&str>, TldrError> {
    let plan = crate::frontmatter::split(plan).map_or(plan, |(_, body)| body);
    let lines: Vec<&str> = plan.split('\n').collect();
    let heading = lines
        .iter()
        .position(|line| line.starts_with("## "))
        .ok_or(TldrError::NotAfterSummary)?;
    let before: Vec<&str> = lines[..heading]
        .iter()
        .copied()
        .filter(|line| !py_strip(line).is_empty())
        .collect();
    let opened = matches!(before.as_slice(), [title, summary]
        if title.starts_with("# ") && !summary.starts_with('#'));
    if !opened || lines[heading].trim_end() != "## TL;DR" {
        return Err(TldrError::NotAfterSummary);
    }
    let end = (heading + 1..lines.len())
        .find(|&i| lines[i].starts_with("## "))
        .unwrap_or(lines.len());
    let bullets: Vec<&str> = lines[heading + 1..end]
        .iter()
        .copied()
        .filter(|line| !py_strip(line).is_empty())
        .collect();
    if !TLDR_BULLETS.contains(&bullets.len()) {
        return Err(TldrError::Count);
    }
    for line in &bullets {
        if !line.starts_with("- ") {
            return Err(TldrError::NotABullet);
        }
        if line.matches('`').count() % 2 == 1 {
            return Err(TldrError::UnpairedBacktick);
        }
        if line.contains("://") || line.contains("www.") {
            return Err(TldrError::Url);
        }
        let outside = outside_spans(line);
        if ["@", "<", ">", "]("].iter().any(|s| outside.contains(s)) {
            return Err(TldrError::Markup);
        }
        if has_reference(&outside) {
            return Err(TldrError::Reference);
        }
        if has_sha(&outside) {
            return Err(TldrError::Sha);
        }
    }
    Ok(bullets)
}

/// The TL;DR comment for `plan`, published as the plan artifact at `plan_url`: its TL;DR
/// bullets unchanged, or a line saying it has none that is usable, and the link to the plan.
pub fn tldr_comment(plan: &str, plan_url: &str) -> String {
    let body = match tldr(plan) {
        Ok(bullets) => bullets.join("\n"),
        Err(_) => "The plan has no usable TL;DR.".to_owned(),
    };
    format!("### Plan TL;DR\n\n{body}\n\nFull plan: {plan_url}\n")
}

/// The full URLs of the artifacts a shadow record links.
#[derive(Clone, Copy, Debug)]
pub struct Artifacts<'a> {
    /// The plan artifact.
    pub plan: &'a str,
    /// The `Plan assessment` artifact.
    pub assessment: &'a str,
    /// The `Plan approval decision` artifact.
    pub decision: &'a str,
}

/// The shadow record as the session posts it: the comment the decision printed, a blank line and
/// the Artifacts line.
pub fn shadow_record(comment: &str, artifacts: &Artifacts<'_>) -> String {
    format!(
        "{comment}\nArtifacts: [Plan]({}), [Plan assessment]({}), [Plan approval decision]({}).\n",
        artifacts.plan, artifacts.assessment, artifacts.decision
    )
}

/// What the floor, the assessment and the decision gave, for a package under any mode but
/// `human`.
#[derive(Clone, Copy, Debug)]
pub struct Assessed<'a> {
    /// The floor verdict the package reports.
    pub floor: &'a FloorRecord,
    /// The decision record.
    pub decision: &'a DecisionRecord,
    /// The `Plan assessment` artifact's URL; none under `dangerously-auto`, which runs no
    /// assessment.
    pub assessment_url: Option<&'a str>,
    /// The decision artifact's URL.
    pub decision_url: &'a str,
    /// The shadow record's URL, in `shadow` mode.
    pub shadow_url: Option<&'a str>,
}

/// What an approval package is made of.
#[derive(Clone, Copy, Debug)]
pub struct Package<'a> {
    /// The bytes of the `plan.md` published as the plan artifact.
    pub plan: &'a [u8],
    /// The TL;DR comment's URL.
    pub tldr_url: &'a str,
    /// The plan artifact's URL.
    pub plan_url: &'a str,
    /// The session's note: the approach and footprint in brief and the open questions, in
    /// Markdown, each line ending in a newline; placed as it is.
    pub note: &'a str,
    /// The lines `tool size plan` printed, or the line saying the size could not be read; none
    /// when the session has no size.
    pub size: &'a [&'a str],
    /// The Package rows of the declared packages.
    pub packages: &'a [String],
    /// The floor, assessment and decision; `None` under plan mode `human`, where none runs.
    pub assessed: Option<Assessed<'a>>,
    /// The Commands section, when the session gives one: its lines, each ending in a newline.
    pub commands: Option<&'a str>,
    /// The binding list: the plan, the analysis and, where one ran, the current round's decision
    /// artefact, each from the publish helper's binding line; empty for none.
    pub bindings: &'a [BindingEntry],
}

/// The Mode line of a package under plan mode `human`.
pub const HUMAN_MODE_LINE: &str =
    "- **Mode `human`:** a person decides; no floor, assessment or decision ran.";

fn decision_name(decision: Decision) -> &'static str {
    match decision {
        Decision::Auto => "auto",
        Decision::Human => "human",
    }
}

/// The assessment's reason as the package shows it: the bounded inert text, in a code span when
/// it holds what a TL;DR line may not hold outside one.
fn reason_text(reason: &str) -> String {
    let text = bounded(reason);
    let unsafe_text = text.contains("://")
        || text.contains("www.")
        || ["@", "<", ">", "]("].iter().any(|s| text.contains(s))
        || has_reference(&text)
        || has_sha(&text);
    if unsafe_text {
        format!("`{text}`")
    } else {
        text
    }
}

/// The approval package: the marker and `Plan sha256:` lines, the binding list from the third
/// line ([`binding_list`], nothing when it is empty), the heading, the TL;DR and plan
/// links, the session's note, the size lines, the floor's hit rules, the Package rows, the band
/// and confidence with the authority triggers listed and the assessment's reason, the mode and
/// decision with their artifacts, and the Commands section. Under plan mode `human` the Floor and
/// Confidence rows are left out and the Mode line is [`HUMAN_MODE_LINE`].
pub fn approval_package(package: &Package<'_>) -> String {
    let mut out = format!(
        "{}\n{}\n{}\n## Approval package: plan\n\n- **[TL;DR]({})** · **[Plan]({})**\n",
        PackageKind::Plan.marker(),
        PackageKind::Plan.digest_line(&digest(package.plan)),
        binding_list(package.bindings),
        package.tldr_url,
        package.plan_url
    );
    out.push_str(package.note);
    for line in package.size {
        out.push_str(line);
        out.push('\n');
    }
    match &package.assessed {
        Some(assessed) => assessed_rows(&mut out, package.packages, assessed),
        None => {
            for row in package.packages {
                out.push_str(row);
                out.push('\n');
            }
            out.push_str(HUMAN_MODE_LINE);
            out.push('\n');
        }
    }
    if let Some(commands) = package.commands {
        out.push('\n');
        out.push_str(commands);
    }
    out
}

/// The Floor row, the Package rows, the Confidence row and the Mode line of a package whose floor
/// ran.
fn assessed_rows(out: &mut String, packages: &[String], assessed: &Assessed<'_>) {
    let hits: Vec<&str> = assessed
        .floor
        .rules
        .iter()
        .filter(|r| r.result == Verdict::Hit)
        .map(|r| r.rule.as_str())
        .collect();
    let floor = if hits.is_empty() {
        "clean".to_owned()
    } else {
        code_list(hits)
    };
    out.push_str(&format!("- **Floor:** {floor}.\n"));
    for row in packages {
        out.push_str(row);
        out.push('\n');
    }
    let record = assessed.decision;
    let judgement = &record.layers.judgement;
    let link = assessed
        .assessment_url
        .map_or_else(String::new, |url| format!(" ([Plan assessment]({url}))"));
    let confidence = match (judgement.status, judgement.band, judgement.confidence) {
        (LayerStatus::NotRun, _, _) => {
            format!("- **Confidence: not run** (mode `{}`)", record.mode.name())
        }
        (LayerStatus::Usable, Some(band), Some(confidence)) => format!(
            "- **Confidence: {} · {confidence}**{}{link}: {}",
            band_name(band),
            requires_maintainer(judgement.into(), &AUTHORITY_TRIGGERS),
            reason_text(judgement.reasons.first().map_or("", String::as_str))
        ),
        _ => format!("- **Confidence: unusable**{link}"),
    };
    out.push_str(&confidence);
    out.push('\n');
    let shadow = assessed
        .shadow_url
        .map_or_else(String::new, |url| format!(", [shadow record]({url})"));
    let judged = if record.judged_decision == record.decision {
        String::new()
    } else {
        format!(
            ", `judged_decision` **{}**",
            decision_name(record.judged_decision)
        )
    };
    out.push_str(&format!(
        "- **Mode `{}`:** decision **{}**{judged} ([decision]({}){shadow}).\n",
        record.mode.name(),
        decision_name(record.decision),
        assessed.decision_url
    ));
}

/// What opens a package's Mode line, before the mode's name.
const MODE_OPEN: &str = "- **Mode `";

/// What follows the mode's name on the Mode line, before the decision.
const MODE_DECISION: &str = "`:** decision **";

/// What opens the judged decision on the Mode line, after the decision.
const MODE_JUDGED: &str = ", `judged_decision` **";

/// What opens the decision artifact's link on the Mode line.
const DECISION_LINK: &str = "([decision](";

/// What opens the shadow record's link on the Mode line.
const SHADOW_LINK: &str = ", [shadow record](";

/// The parts of a package's Mode line.
struct ModeLine<'a> {
    decision: Decision,
    judged: Option<Decision>,
    decision_url: &'a str,
    shadow_url: Option<&'a str>,
}

fn decision_of(word: &str) -> Option<Decision> {
    [Decision::Auto, Decision::Human]
        .into_iter()
        .find(|decision| decision_name(*decision) == word)
}

/// The URL `rest` opens with, up to the `)` that closes its link, and what follows.
fn link_of(rest: &str) -> Option<(&str, &str)> {
    let (url, after) = rest.split_once(')')?;
    (!url.is_empty()).then_some((url, after))
}

/// One Mode line as [`approval_package`] writes it, or nothing.
fn mode_line(line: &str) -> Option<ModeLine<'_>> {
    let rest = line.trim_end().strip_prefix(MODE_OPEN)?;
    let (mode, rest) = rest.split_once(MODE_DECISION)?;
    if mode.is_empty() || mode.contains('`') {
        return None;
    }
    let (word, mut rest) = rest.split_once("**")?;
    let decision = decision_of(word)?;
    let mut judged = None;
    if let Some(after) = rest.strip_prefix(MODE_JUDGED) {
        let (word, after) = after.split_once("**")?;
        judged = Some(decision_of(word)?);
        rest = after;
    }
    let (decision_url, rest) = link_of(rest.strip_prefix(" ")?.strip_prefix(DECISION_LINK)?)?;
    let (shadow_url, rest) = match rest.strip_prefix(SHADOW_LINK) {
        Some(after) => {
            let (url, after) = link_of(after)?;
            (Some(url), after)
        }
        None => (None, rest),
    };
    (rest == ").").then_some(ModeLine {
        decision,
        judged,
        decision_url,
        shadow_url,
    })
}

/// The last Mode line of the package `body`, lines split at LF.
fn package_mode(body: &str) -> Option<ModeLine<'_>> {
    body.split('\n').filter_map(mode_line).next_back()
}

/// The shadow record's URL that the package `body`'s Mode line links; `None` when the body has
/// no Mode line, or the line no shadow record link, as outside `shadow` mode.
pub fn shadow_record_link(body: &str) -> Option<&str> {
    package_mode(body)?.shadow_url
}

/// The `Plan approval decision` artifact's URL that the package `body`'s Mode line links;
/// `None` when the body has no Mode line. For display only: the decision artefact is located by
/// the number in the record's `decision` entry, never by this link.
pub fn decision_link(body: &str) -> Option<&str> {
    Some(package_mode(body)?.decision_url)
}

/// The decision plan approval judged, as the package `body`'s Mode line gives it: its
/// `judged_decision`, or the decision when the line has none because the two agree; `None` when
/// the body has no Mode line.
pub fn judged_decision(body: &str) -> Option<Decision> {
    let mode = package_mode(body)?;
    Some(mode.judged.unwrap_or(mode.decision))
}
