//! The built-in `junit` report converter: a gates round's CTRF report as JUnit XML, rendered
//! in-process.
//!
//! [`render`] writes the XML declaration, one `<testsuites>` holding one `<testsuite>`, both named
//! after `results.tool.name`, and one `<testcase>` per test, indented by two spaces per level and
//! ending in a newline. Times are seconds with three decimals, from `summary.duration` and each
//! test's `duration`. A test's child depends on its status:
//!
//! ```text
//! passed                         no child
//! failed, rawStatus "timeout"    <error type="timeout" message=...>trace</error>
//! failed                         <failure type="failed" message=...>trace</failure>
//! other                          <error type="other" message=...>trace</error>
//! skipped, pending               <skipped message=... />
//! ```
//!
//! `<system-out>` holds the test's `stdout` lines joined by LF, or else its `trace`, and is left out
//! when both are empty. Text escapes `&`, `<` and `>`; attributes also escape `"`, tab, LF and CR.
//! Characters XML 1.0 does not allow (control characters other than tab, LF and CR, U+FFFE and
//! U+FFFF) become U+FFFD, so a colour code shows as U+FFFD followed by `[31m`.

use mintswarm_domain::ctrf::{Report, Status, Test};

/// The XML declaration, the document's first line.
const DECLARATION: &str = "<?xml version='1.0' encoding='UTF-8'?>";

/// `report` as a JUnit XML document.
pub fn render(report: &Report) -> String {
    let tool = &report.results.tool.name;
    let tests = &report.results.tests;
    let count = |pick: fn(&Test) -> bool| tests.iter().filter(|test| pick(test)).count();
    let failures = count(|test| test.status == Status::Failed && !timed_out(test));
    let errors = count(|test| test.status == Status::Other || timed_out(test));
    let skipped = count(|test| matches!(test.status, Status::Skipped | Status::Pending));
    let time = seconds(report.results.summary.duration);
    let total = tests.len();

    let mut xml = String::new();
    xml.push_str(DECLARATION);
    xml.push('\n');
    xml.push_str(&format!(
        "<testsuites name=\"{}\" tests=\"{total}\" failures=\"{failures}\" errors=\"{errors}\" \
         time=\"{time}\">\n",
        attribute(tool)
    ));
    xml.push_str(&format!(
        "  <testsuite name=\"{}\" tests=\"{total}\" failures=\"{failures}\" errors=\"{errors}\" \
         skipped=\"{skipped}\" time=\"{time}\"",
        attribute(tool)
    ));
    if !report.timestamp.is_empty() {
        xml.push_str(&format!(" timestamp=\"{}\"", attribute(&report.timestamp)));
    }
    if tests.is_empty() {
        xml.push_str(" />\n");
    } else {
        xml.push_str(">\n");
        for test in tests {
            testcase(&mut xml, test, tool);
        }
        xml.push_str("  </testsuite>\n");
    }
    xml.push_str("</testsuites>\n");
    xml
}

/// Whether `test` failed by timing out.
fn timed_out(test: &Test) -> bool {
    test.status == Status::Failed && test.raw_status.as_deref() == Some("timeout")
}

/// Appends the `<testcase>` of `test`, run by `tool`, to `xml`.
fn testcase(xml: &mut String, test: &Test, tool: &str) {
    xml.push_str(&format!(
        "    <testcase name=\"{}\" classname=\"{}\" time=\"{}\"",
        attribute(&test.name),
        attribute(tool),
        seconds(test.duration)
    ));
    let trace = test.trace.as_deref().unwrap_or_default();
    let child = match test.status {
        Status::Passed => None,
        Status::Failed if timed_out(test) => Some(("error", "timeout", trace)),
        Status::Failed => Some(("failure", "failed", trace)),
        Status::Other => Some(("error", "other", trace)),
        Status::Skipped | Status::Pending => Some(("skipped", "", "")),
    };
    let out = match &test.stdout {
        Some(lines) if !lines.is_empty() => lines.join("\n"),
        _ => trace.to_owned(),
    };
    if child.is_none() && out.is_empty() {
        xml.push_str(" />\n");
        return;
    }
    xml.push_str(">\n");
    if let Some((element, kind, text)) = child {
        xml.push_str(&format!("      <{element}"));
        if !kind.is_empty() {
            xml.push_str(&format!(" type=\"{kind}\""));
        }
        if let Some(message) = &test.message {
            xml.push_str(&format!(" message=\"{}\"", attribute(message)));
        }
        if text.is_empty() {
            xml.push_str(" />\n");
        } else {
            xml.push_str(&format!(">{}</{element}>\n", text_of(text)));
        }
    }
    if !out.is_empty() {
        xml.push_str(&format!(
            "      <system-out>{}</system-out>\n",
            text_of(&out)
        ));
    }
    xml.push_str("    </testcase>\n");
}

/// `ms` milliseconds as seconds with three decimals.
fn seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// Whether XML 1.0 allows `c`.
fn allowed(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{fffe}' && c != '\u{ffff}')
}

/// `value` as element text.
fn text_of(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if allowed(c) => out.push(c),
            _ => out.push('\u{fffd}'),
        }
    }
    out
}

/// `value` as an attribute value between double quotes.
fn attribute(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#09;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            c if allowed(c) => out.push(c),
            _ => out.push('\u{fffd}'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{attribute, seconds, text_of};

    #[test]
    fn seconds_have_three_decimals() {
        assert_eq!(seconds(0), "0.000");
        assert_eq!(seconds(1234), "1.234");
        assert_eq!(seconds(60_005), "60.005");
    }

    #[test]
    fn text_and_attributes_escape_and_replace() {
        assert_eq!(
            text_of("a<b>&\"\n\x1b[31m"),
            "a&lt;b&gt;&amp;\"\n\u{fffd}[31m"
        );
        assert_eq!(
            attribute("a<\"\t\n\r\u{ffff}"),
            "a&lt;&quot;&#09;&#10;&#13;\u{fffd}"
        );
    }
}
