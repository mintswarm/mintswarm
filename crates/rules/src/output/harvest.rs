//! The run harvest: what a Claude Code subagent transcript says about its run, read with the
//! same lenient decoding as [`super::capture_transcript`].
//!
//! The transcript is split into lines with universal newlines, and each line is decoded as
//! `json.loads` does; a line that does not decode, or is not an object, is skipped. [`harvest`]
//! gives:
//!
//! - the first and last `timestamp` of any record, in Unix nanoseconds ([`parse_timestamp`]);
//! - the **messages**: the records of `type: assistant` whose `message.role` is `assistant` and
//!   whose `message.id` is a non-empty string, grouped by that id, in order of first appearance.
//!   A message's usage is the `usage` object of the id's last record whose `message.model` is not
//!   `<synthetic>`; a record without an id, or with model `<synthetic>`, carries no usage, and a
//!   record without an id is no message. A message whose records are all `<synthetic>` is still a
//!   message, without usage. Its model is that of its last record that is not `<synthetic>`, else
//!   of its first record;
//! - the **tool uses**: each `tool_use` block, with a non-empty string `id`, of those assistant
//!   records, once per id, with its `name`, its `input.command` when that is a string, its
//!   record's timestamp and the timestamp of the first `user` record holding a `tool_result`
//!   block whose `tool_use_id` is that id;
//! - the **phases**: each `<!-- mintswarm: fact phase <name> -->` marker ([`fact_markers`]) in
//!   the `text` blocks of the assistant records, in order, with its record's timestamp and its
//!   ordinal, the 1-based count of the run's phases of that name up to it. A phase is in effect
//!   from the record that declares it, that record included, to the next declaration. A tool
//!   use names the phase in effect at its record. A message names the last phase declared in any
//!   of its records, so the turn that declares a phase belongs to it, even when the marker comes
//!   after a thinking record; a message that declares none names the phase in effect at its first
//!   record;
//! - the **final reply**: whether the transcript's last `assistant` or `user` record is an
//!   assistant record whose message holds no `tool_use` block and whose `message.stop_reason` is
//!   the string `end_turn`. A null or absent `stop_reason`, as a record written mid-message
//!   carries, is no final reply.
//!
//! Only `text` blocks are read for markers, never thinking blocks or tool input, and a marker
//! inside a fenced block of the text is not read.

use super::pyjson::{self, Object, Value};
use mintswarm_domain::time::days_from_civil;

/// The model of the records Claude Code writes itself, which carry no usage.
pub const SYNTHETIC: &str = "<synthetic>";

/// The fact-marker kind that declares a phase.
pub const PHASE: &str = "phase";

/// A message's token usage, as the API reports it: `input` excludes both cache classes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// `input_tokens`: uncached input.
    pub input: u64,
    /// `output_tokens`.
    pub output: u64,
    /// `cache_read_input_tokens`.
    pub cache_read: u64,
    /// `cache_creation_input_tokens`.
    pub cache_creation: u64,
}

/// One message: the records that share a `message.id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// The `message.id`.
    pub id: String,
    /// The model of its last record that is not `<synthetic>`, else of its first record.
    pub model: Option<String>,
    /// The timestamp of its first record that has one, in Unix nanoseconds.
    pub start: Option<u64>,
    /// The timestamp of its last record that has one, in Unix nanoseconds.
    pub end: Option<u64>,
    /// The usage of its last record that is not `<synthetic>` and carries one.
    pub usage: Option<Usage>,
    /// The index in [`Harvest::phases`] of the phase in effect at its first record.
    pub phase: Option<usize>,
}

/// One tool use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolUse {
    /// The block's `id`.
    pub id: String,
    /// The tool's `name`.
    pub name: String,
    /// `input.command`, when it is a string.
    pub command: Option<String>,
    /// The timestamp of its record.
    pub start: Option<u64>,
    /// The timestamp of the first `user` record holding its `tool_result`.
    pub end: Option<u64>,
    /// The index in [`Harvest::phases`] of the phase in effect at its record.
    pub phase: Option<usize>,
}

/// One declared phase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhaseMark {
    /// The phase's name.
    pub name: String,
    /// Its 1-based count among the run's phases of that name.
    pub ordinal: u32,
    /// The timestamp of the record that declares it.
    pub start: Option<u64>,
}

/// What [`harvest`] read from a transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Harvest {
    /// The first record timestamp, in Unix nanoseconds.
    pub first: Option<u64>,
    /// The last record timestamp, in Unix nanoseconds.
    pub last: Option<u64>,
    /// The messages, in order of first appearance.
    pub messages: Vec<Message>,
    /// The tool uses, in order.
    pub tool_uses: Vec<ToolUse>,
    /// The declared phases, in order.
    pub phases: Vec<PhaseMark>,
    /// Whether the last `assistant` or `user` record is an assistant record without a
    /// `tool_use` block whose `stop_reason` is `end_turn`.
    pub final_reply: bool,
}

/// One fact marker: `<!-- mintswarm: fact <kind> <value> -->`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactMarker {
    pub kind: String,
    pub value: String,
}

/// Whether `value` is the string `s`.
fn is(value: Option<&Value>, s: &str) -> bool {
    value.and_then(Value::as_str).is_some_and(|v| v.is(s))
}

/// The string `value` holds, when it is one without a lone surrogate.
fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).and_then(|s| s.as_str())
}

/// The non-empty string `value` holds.
fn non_empty(value: Option<&Value>) -> Option<&str> {
    text(value).filter(|s| !s.is_empty())
}

fn object(value: Option<&Value>) -> Option<&Object> {
    match value {
        Some(Value::Object(object)) => Some(object),
        _ => None,
    }
}

fn blocks(message: &Object) -> &[Value] {
    match message.get("content") {
        Some(Value::Array(items)) => items,
        _ => &[],
    }
}

/// The usage object `value`, its missing or non-integer counts read as 0.
fn usage(value: &Object) -> Usage {
    let count = |key| value.get(key).and_then(Value::as_u64).unwrap_or(0);
    Usage {
        input: count("input_tokens"),
        output: count("output_tokens"),
        cache_read: count("cache_read_input_tokens"),
        cache_creation: count("cache_creation_input_tokens"),
    }
}

/// Reads the run harvest from a Claude Code subagent transcript, as the module docs describe.
pub fn harvest(transcript: &str) -> Harvest {
    let mut out = Harvest::default();
    let mut phase_counts: Vec<(String, u32)> = Vec::new();
    let normalised = transcript.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalised.split('\n') {
        let Ok(Value::Object(record)) = pyjson::loads(line) else {
            continue;
        };
        let time = text(record.get("timestamp")).and_then(parse_timestamp);
        if let Some(time) = time {
            out.first.get_or_insert(time);
            out.last = Some(time);
        }
        if is(record.get("type"), "user") {
            out.final_reply = false;
            pair_results(&record, time, &mut out.tool_uses);
            continue;
        }
        if !is(record.get("type"), "assistant") {
            continue;
        }
        let message = object(record.get("message"));
        out.final_reply = message.is_some_and(ends_turn);
        let Some(message) = message else {
            continue;
        };
        if !is(message.get("role"), "assistant") {
            continue;
        }
        let declared_before = out.phases.len();
        for block in blocks(message) {
            let Value::Object(block) = block else {
                continue;
            };
            if !is(block.get("type"), "text") {
                continue;
            }
            let Some(body) = text(block.get("text")) else {
                continue;
            };
            for marker in fact_markers(body) {
                if marker.kind != PHASE {
                    continue;
                }
                let ordinal = match phase_counts.iter_mut().find(|(n, _)| *n == marker.value) {
                    Some((_, count)) => {
                        *count += 1;
                        *count
                    }
                    None => {
                        phase_counts.push((marker.value.clone(), 1));
                        1
                    }
                };
                out.phases.push(PhaseMark {
                    name: marker.value,
                    ordinal,
                    start: time,
                });
            }
        }
        let current = out.phases.len().checked_sub(1);
        if let Some(id) = non_empty(message.get("id")) {
            let model = text(message.get("model"));
            let synthetic = model == Some(SYNTHETIC);
            let index = match out.messages.iter().position(|m| m.id == id) {
                Some(index) => index,
                None => {
                    out.messages.push(Message {
                        id: id.to_owned(),
                        model: model.map(str::to_owned),
                        start: None,
                        end: None,
                        usage: None,
                        phase: current,
                    });
                    out.messages.len() - 1
                }
            };
            let entry = &mut out.messages[index];
            if out.phases.len() > declared_before {
                entry.phase = current;
            }
            if let Some(time) = time {
                entry.start.get_or_insert(time);
                entry.end = Some(time);
            }
            if !synthetic {
                if let Some(model) = model {
                    entry.model = Some(model.to_owned());
                }
                if let Some(found) = object(message.get("usage")) {
                    entry.usage = Some(usage(found));
                }
            }
            for block in blocks(message) {
                let Value::Object(block) = block else {
                    continue;
                };
                if !is(block.get("type"), "tool_use") {
                    continue;
                }
                let Some(use_id) = non_empty(block.get("id")) else {
                    continue;
                };
                if out.tool_uses.iter().any(|u| u.id == use_id) {
                    continue;
                }
                out.tool_uses.push(ToolUse {
                    id: use_id.to_owned(),
                    name: text(block.get("name")).unwrap_or_default().to_owned(),
                    command: object(block.get("input"))
                        .and_then(|input| text(input.get("command")))
                        .map(str::to_owned),
                    start: time,
                    end: None,
                    phase: current,
                });
            }
        }
    }
    out
}

/// Whether an assistant `message` ends its turn: `stop_reason` `end_turn` and no `tool_use`
/// block.
fn ends_turn(message: &Object) -> bool {
    is(message.get("stop_reason"), "end_turn")
        && !blocks(message)
            .iter()
            .any(|block| matches!(block, Value::Object(b) if is(b.get("type"), "tool_use")))
}

/// Sets the end of each tool use a `tool_result` block of the user `record` answers, when it has
/// none yet.
fn pair_results(record: &Object, time: Option<u64>, uses: &mut [ToolUse]) {
    let Some(message) = object(record.get("message")) else {
        return;
    };
    for block in blocks(message) {
        let Value::Object(block) = block else {
            continue;
        };
        if !is(block.get("type"), "tool_result") {
            continue;
        }
        let Some(id) = non_empty(block.get("tool_use_id")) else {
            continue;
        };
        if let Some(found) = uses.iter_mut().find(|u| u.id == id && u.end.is_none()) {
            found.end = time.or(found.start);
        }
    }
}

/// Whether `token` is a marker kind or value: ASCII lower-case letters, digits and `-`, starting
/// with a letter or digit.
fn is_token(token: &str) -> bool {
    let mut chars = token.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The marker a line holds: trimmed, exactly `<!-- mintswarm: fact <kind> <value> -->`, single
/// spaces, kind and value each a token.
fn marker(line: &str) -> Option<FactMarker> {
    let inner = line
        .trim()
        .strip_prefix("<!-- mintswarm: fact ")?
        .strip_suffix(" -->")?;
    let (kind, value) = inner.split_once(' ')?;
    (is_token(kind) && is_token(value)).then(|| FactMarker {
        kind: kind.to_owned(),
        value: value.to_owned(),
    })
}

/// A fence opener: up to three spaces, then three or more backticks or tildes, anything after.
fn fence_open(line: &str) -> Option<(char, usize)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let fence = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let run = rest.len() - rest.trim_start_matches(fence).len();
    (run >= 3).then_some((fence, run))
}

/// Whether `line` closes a fence of `run` × `fence`: up to three spaces, at least `run` of the
/// same character and nothing else but trailing whitespace.
fn fence_closes(line: &str, fence: char, run: usize) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    let after = rest.trim_start_matches(fence);
    rest.len() - after.len() >= run && after.trim().is_empty()
}

/// The fact markers of one text block, in order: each line that, trimmed, is
/// `<!-- mintswarm: fact <kind> <value> -->` with single spaces, kind and value each ASCII
/// lower-case letters, digits and `-`, starting with a letter or digit. Lines inside a backtick
/// or tilde fence are skipped; the end of the text closes a fence still open.
pub fn fact_markers(text: &str) -> Vec<FactMarker> {
    let mut out = Vec::new();
    let mut open: Option<(char, usize)> = None;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        match open {
            Some((fence, run)) => {
                if fence_closes(line, fence, run) {
                    open = None;
                }
            }
            None => {
                if let Some(found) = fence_open(line) {
                    open = Some(found);
                } else if let Some(found) = marker(line) {
                    out.push(found);
                }
            }
        }
    }
    out
}

/// The `len` ASCII digits at `bytes[at..]`, as a number.
fn digits(bytes: &[u8], at: usize, len: usize) -> Option<u64> {
    let slice = bytes.get(at..at + len)?;
    slice.iter().try_fold(0u64, |n, &b| {
        b.is_ascii_digit().then(|| n * 10 + u64::from(b - b'0'))
    })
}

/// The Unix nanoseconds an RFC 3339 timestamp names: `YYYY-MM-DDTHH:MM:SS`, an optional
/// fraction of one or more digits (beyond nanoseconds cut off), then `Z` or `±HH:MM`. A date
/// before 1970, a value out of range or anything else is `None`.
pub fn parse_timestamp(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let days = days_from_civil(digits(b, 0, 4)?, digits(b, 5, 2)?, digits(b, 8, 2)?)?;
    let (hour, minute, second) = (digits(b, 11, 2)?, digits(b, 14, 2)?, digits(b, 17, 2)?);
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut at = 19;
    let mut nanos = 0u64;
    if b[at] == b'.' {
        at += 1;
        let start = at;
        while at < b.len() && b[at].is_ascii_digit() {
            if at - start < 9 {
                nanos = nanos * 10 + u64::from(b[at] - b'0');
            }
            at += 1;
        }
        let len = at - start;
        if len == 0 {
            return None;
        }
        for _ in len..9 {
            nanos *= 10;
        }
    }
    let offset: i64 = match &b[at..] {
        [b'Z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (h, m) = (digits(b, at + 1, 2)?, digits(b, at + 4, 2)?);
            if h > 23 || m > 59 {
                return None;
            }
            let minutes = i64::try_from(h * 60 + m).ok()?;
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => return None,
    };
    let local = i64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).ok()?;
    let secs = u64::try_from(local.checked_sub(offset * 60)?).ok()?;
    secs.checked_mul(1_000_000_000)?.checked_add(nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(String, String)> {
        fact_markers(text)
            .into_iter()
            .map(|m| (m.kind, m.value))
            .collect()
    }

    fn pair(kind: &str, value: &str) -> (String, String) {
        (kind.to_owned(), value.to_owned())
    }

    #[test]
    fn marker_grammar() {
        let accepted = [
            "<!-- mintswarm: fact phase build -->",
            "   <!-- mintswarm: fact phase build -->  ",
            "<!-- mintswarm: fact phase 2nd-pass -->",
            "<!-- mintswarm: fact phase a -->",
        ];
        for line in accepted {
            assert_eq!(kinds(line).len(), 1, "{line:?}");
        }
        let rejected = [
            "<!-- mintswarm: fact phase Build -->",
            "<!-- mintswarm: fact phase -build -->",
            "<!-- mintswarm: fact phase build_x -->",
            "<!-- mintswarm: fact phase -->",
            "<!-- mintswarm: fact phase build extra -->",
            "<!--  mintswarm: fact phase build -->",
            "<!-- mintswarm: fact  phase build -->",
            "<!-- mintswarm: phase build -->",
            "text <!-- mintswarm: fact phase build -->",
            "<!-- mintswarm: fact phase build --> text",
            "<!-- mintswarm: fact phase bu ild -->",
        ];
        for line in rejected {
            assert!(kinds(line).is_empty(), "{line:?}");
        }
        assert_eq!(
            kinds("<!-- mintswarm: fact verdict pass -->"),
            [pair("verdict", "pass")]
        );
    }

    #[test]
    fn markers_in_fences_are_not_read() {
        let backticks =
            "```\n<!-- mintswarm: fact phase a -->\n```\n<!-- mintswarm: fact phase b -->";
        assert_eq!(kinds(backticks), [pair("phase", "b")]);
        let tildes =
            "~~~text\n<!-- mintswarm: fact phase a -->\n~~~\n<!-- mintswarm: fact phase b -->";
        assert_eq!(kinds(tildes), [pair("phase", "b")]);
        let document = "````markdown\n# Doc\n```\n<!-- mintswarm: fact phase a -->\n```\n\
                        <!-- mintswarm: fact phase c -->\n````\n<!-- mintswarm: fact phase b -->";
        assert_eq!(kinds(document), [pair("phase", "b")]);
    }

    #[test]
    fn closers_must_match_the_opener() {
        let shorter =
            "````\n```\n<!-- mintswarm: fact phase a -->\n````\n<!-- mintswarm: fact phase b -->";
        assert_eq!(kinds(shorter), [pair("phase", "b")]);
        let other_char = "```\n~~~\n<!-- mintswarm: fact phase a -->\n```  \n\
                          <!-- mintswarm: fact phase b -->";
        assert_eq!(kinds(other_char), [pair("phase", "b")]);
        let with_text = "```\n``` text\n<!-- mintswarm: fact phase a -->";
        assert!(kinds(with_text).is_empty());
        let indented = "   ```\n<!-- mintswarm: fact phase a -->\n    ```\n";
        assert!(kinds(indented).is_empty());
        let deep = "    ```\n<!-- mintswarm: fact phase a -->";
        assert_eq!(kinds(deep), [pair("phase", "a")]);
    }

    #[test]
    fn open_fence_ends_with_its_block() {
        let transcript = [
            r#"{"type":"assistant","message":{"role":"assistant","id":"m1","model":"claude-x","content":[{"type":"text","text":"```\n<!-- mintswarm: fact phase hidden -->"}]}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","id":"m1","model":"claude-x","content":[{"type":"text","text":"<!-- mintswarm: fact phase shown -->"}]}}"#,
        ]
        .join("\n");
        let names: Vec<_> = harvest(&transcript)
            .phases
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["shown"]);
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_timestamp("1970-01-01T00:00:01.5Z"),
            Some(1_500_000_000)
        );
        assert_eq!(
            parse_timestamp("2026-12-03T23:43:54.262Z"),
            Some(1_796_341_434_262_000_000)
        );
        assert_eq!(
            parse_timestamp("2026-12-04T01:43:54.262+02:00"),
            parse_timestamp("2026-12-03T23:43:54.262Z")
        );
        assert_eq!(
            parse_timestamp("1970-01-01T00:00:00.1234567891Z"),
            Some(123_456_789)
        );
        for bad in [
            "2026-12-03 23:43:54Z",
            "2026-12-03T23:43:54",
            "2026-12-03T24:00:00Z",
            "2026-02-30T00:00:00Z",
            "2026-12-03T23:43:54.Z",
            "2026-12-03T23:43:54+0200",
            "1969-12-31T23:59:59Z",
            "1970-01-01T00:00:00+00:01",
            "x",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad}");
        }
    }

    #[test]
    fn tool_results_pair_with_their_uses() {
        let transcript = [
            r#"{"type":"assistant","timestamp":"1970-01-01T00:00:01Z","message":{"role":"assistant","id":"m1","model":"claude-x","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls -l"}}]}}"#,
            r#"{"type":"assistant","timestamp":"1970-01-01T00:00:02Z","message":{"role":"assistant","id":"m1","model":"claude-x","content":[{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"/x"}}]}}"#,
            r#"{"type":"user","timestamp":"1970-01-01T00:00:04Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"x"}]}}"#,
            r#"{"type":"user","timestamp":"1970-01-01T00:00:05Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"again"}]}}"#,
        ]
        .join("\n");
        let found = harvest(&transcript);
        let s = 1_000_000_000;
        assert_eq!(found.tool_uses.len(), 2);
        assert_eq!(found.tool_uses[0].command.as_deref(), Some("ls -l"));
        assert_eq!(found.tool_uses[0].end, None);
        assert_eq!(found.tool_uses[1].command, None);
        assert_eq!(found.tool_uses[1].start, Some(2 * s));
        assert_eq!(found.tool_uses[1].end, Some(4 * s));
        assert_eq!((found.first, found.last), (Some(s), Some(5 * s)));
    }
}
