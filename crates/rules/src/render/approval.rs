//! What the session posts around a plan approval: the TL;DR check (step 1 of
//! `.mintswarm/dogfood/plan-approval/README.md` and rule 11 of `.mintswarm/pipelines/agents/plan.md`),
//! the shadow record with its Artifacts line, and the readers of the approval package's Mode line.
//! The package itself is the template `pipelines/templates/packages/plan.md` of the session's
//! checkout.
//!
//! [`shadow_record_link`], [`decision_link`] and [`judged_decision`] read a package's Mode line
//! back: the links it carries and the decision plan approval judged. A `human` package has none.
//! [`decision_link`] is for display only: nothing locates the decision artefact by it, since the
//! plane takes the artefact's number from the record's `decision` entry
//! ([`bound`](super::decision::bound)).

use mintswarm_domain::records::Decision;

use crate::markdown::py_strip;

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

fn decision_name(decision: Decision) -> &'static str {
    match decision {
        Decision::Auto => "auto",
        Decision::Human => "human",
    }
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
