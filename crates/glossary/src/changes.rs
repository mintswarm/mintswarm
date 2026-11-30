//! The glossary changes a stage artefact proposes: the changes file's format, [`Changes`], and
//! the reader of an artefact's `## Glossary` section, [`section_changes`], as the stage fragment
//! `.mintswarm/stages/fragments/glossary.md` defines it. `mintswarm-runner tool glossary propose
//! --changes-from` commits what they read, and `tool plan-decision` lists it in a judged plan
//! approval.

use mintswarm_config::parse_yaml;
use mintswarm_domain::glossary::Entry;
use mintswarm_domain::tenets::Line;
use serde::Deserialize;
use serde_json::Value;

/// The heading of the section of a stage artefact that holds its glossary changes.
pub const SECTION: &str = "## Glossary";

/// A proposal's changes file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    /// Entries to add, or to replace the entry with the same term.
    #[serde(default)]
    pub terms: Vec<Entry>,
    /// Terms to delete.
    #[serde(default)]
    pub remove: Vec<Line>,
}

/// The changes the `## Glossary` section of a stage artefact holds: the text of its single
/// fenced `yaml` block, or `None` when the section is the line `None.`, empty or absent.
/// Headings and fences are found as Markdown finds them: a `# ` or `## ` heading inside a fenced
/// block neither starts nor ends a section. The section ends at the next `# ` or `## ` heading.
pub fn section_changes(markdown: &str) -> Result<Option<String>, String> {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut open: Option<(char, usize)> = None;
    let mut headings = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let mark = trimmed.chars().next().filter(|c| *c == '`' || *c == '~');
        let run = mark.map_or(0, |c| trimmed.chars().take_while(|x| *x == c).count());
        match (open, mark) {
            (Some((c, n)), Some(m)) if m == c && run >= n && trimmed[run..].trim().is_empty() => {
                open = None;
            }
            (Some(_), _) => {}
            (None, Some(m)) if run >= 3 => open = Some((m, run)),
            (None, _) if line.starts_with("# ") || line.starts_with("## ") => headings.push(i),
            (None, _) => {}
        }
    }
    let sections: Vec<usize> = headings
        .iter()
        .copied()
        .filter(|&i| lines[i].trim_end() == SECTION)
        .collect();
    let start = match sections.as_slice() {
        [] => return Ok(None),
        [start] => *start,
        _ => {
            return Err(format!(
                "the artefact has {} `{SECTION}` sections, expected at most one",
                sections.len()
            ));
        }
    };
    let end = headings
        .iter()
        .copied()
        .find(|&i| i > start)
        .unwrap_or(lines.len());
    let body = &lines[start + 1..end];
    let mut blocks: Vec<String> = Vec::new();
    let mut nones = 0;
    let mut at = 0;
    while at < body.len() {
        let line = body[at].trim_end();
        at += 1;
        if line.trim().is_empty() {
            continue;
        }
        if line == "None." {
            nones += 1;
            continue;
        }
        if line == "```yaml" {
            let close = body[at..]
                .iter()
                .position(|l| l.trim_end() == "```")
                .ok_or(format!("the yaml block in `{SECTION}` is not closed"))?;
            blocks.push(
                body[at..at + close]
                    .iter()
                    .map(|l| format!("{l}\n"))
                    .collect(),
            );
            at += close + 1;
            continue;
        }
        return Err(format!(
            "`{SECTION}` holds {line:?}, which is neither `None.` nor a ```yaml block"
        ));
    }
    match (blocks.len(), nones) {
        (0, _) if nones <= 1 => Ok(None),
        (1, 0) => Ok(blocks.pop()),
        (0, _) => Err(format!("`{SECTION}` holds `None.` more than once")),
        (1, _) => Err(format!(
            "`{SECTION}` holds both `None.` and a yaml block; it holds one or the other"
        )),
        (n, _) => Err(format!("`{SECTION}` holds {n} yaml blocks, expected one")),
    }
}

/// `text`, in the changes file's format, as [`Changes`]; `what` names it in errors.
pub fn parse_changes(text: &str, what: &str) -> Result<Changes, String> {
    let value = parse_yaml(text).map_err(|e| format!("{what} is not YAML: {e}"))?;
    if !matches!(value, Value::Object(_)) {
        return Err(format!("{what} must be a mapping with terms and remove"));
    }
    serde_json::from_value(value).map_err(|e| format!("{what}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "# Plan: x\n\nOne line.\n\n## Steps\n1. **Do** — files: none;\n";

    #[test]
    fn a_glossary_section_yields_its_yaml_block() {
        let doc = format!(
            "{PLAN}\n## Glossary\n\n```yaml\nterms:\n  # a comment, not a heading\n  - {{ term: \"x\", definition: \"An x.\", kind: \"project\" }}\nremove: [\"y\"]\n```\n"
        );
        let yaml = section_changes(&doc).expect("readable").expect("a block");
        assert!(yaml.starts_with("terms:\n  # a comment"), "{yaml}");
        let parsed = parse_changes(&yaml, "the block").expect("changes");
        assert_eq!(parsed.terms.len(), 1);
        assert_eq!(parsed.remove.len(), 1);
    }

    #[test]
    fn none_an_empty_section_or_no_section_proposes_nothing() {
        for doc in [
            format!("{PLAN}\n## Glossary\n\nNone.\n"),
            format!("{PLAN}\n## Glossary\n\n## Risks\nSome.\n"),
            PLAN.to_owned(),
            format!("{PLAN}\n```markdown\n## Glossary\n```yaml\nterms: []\n```\n```\n"),
        ] {
            assert_eq!(section_changes(&doc), Ok(None), "{doc}");
        }
    }

    #[test]
    fn a_section_ends_at_the_next_heading() {
        let doc =
            format!("{PLAN}\n## Glossary\nNone.\n## Questions\n```yaml\nterms: []\n```\nprose\n");
        assert_eq!(section_changes(&doc), Ok(None));
        let doc = format!(
            "{PLAN}\n## Glossary\n```yaml\nremove: [\"y\"]\n```\n## Questions\nprose\n```yaml\nterms: []\n```\n"
        );
        assert_eq!(
            section_changes(&doc),
            Ok(Some("remove: [\"y\"]\n".to_owned()))
        );
    }

    #[test]
    fn two_blocks_or_other_text_are_usage_errors() {
        let block = "```yaml\nremove: [\"y\"]\n```\n";
        for (doc, says) in [
            (
                format!("{PLAN}\n## Glossary\n{block}\n{block}"),
                "2 yaml blocks",
            ),
            (format!("{PLAN}\n## Glossary\nNone.\n{block}"), "both"),
            (format!("{PLAN}\n## Glossary\nSome prose.\n"), "neither"),
            (
                format!("{PLAN}\n## Glossary\n```json\n{{}}\n```\n"),
                "neither",
            ),
            (
                format!("{PLAN}\n## Glossary\n```yaml\nterms: []\n"),
                "not closed",
            ),
            (
                format!("{PLAN}\n## Glossary\nNone.\n\n## Glossary\nNone.\n"),
                "2 `## Glossary` sections",
            ),
        ] {
            let err = section_changes(&doc).expect_err(&doc);
            assert!(err.contains(says), "{err}");
        }
    }
}
