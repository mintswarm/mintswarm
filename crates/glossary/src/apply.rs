//! Applying a set of glossary changes to a glossary text entry by entry, and writing a glossary
//! PR's title and body.

use mintswarm_domain::glossary::{self, Changes, Entry, FILE, Glossary, key};
use mintswarm_domain::tenets::Line;

/// The marker line every proposal's PR body carries.
pub const MARKER: &str = "<!-- mintswarm: glossary -->";

/// What a set of changes did: the terms added, changed and removed, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Terms that are new.
    pub added: Vec<String>,
    /// Terms whose entry was replaced.
    pub changed: Vec<String>,
    /// Terms deleted.
    pub removed: Vec<String>,
}

/// `text`, a glossary file, with `changes` applied entry by entry, and what they did. The text
/// outside the edited entries (the header comment, the other entries) is kept byte for byte.
pub fn apply(text: &str, changes: &Changes) -> Result<(String, Summary), String> {
    let current = decode(text)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("  - term:"))
        .map(|(i, _)| i)
        .collect();
    if starts.len() != current.terms.len() {
        return Err(format!(
            "{FILE} is not laid out one `  - term:` block per entry, so it can't be edited entry by entry"
        ));
    }
    let header: String = lines[..starts.first().copied().unwrap_or(lines.len())].concat();
    let mut blocks: Vec<(String, String)> = starts
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = starts.get(i + 1).copied().unwrap_or(lines.len());
            let block = lines[start..end].concat();
            let block = block.trim_end().to_owned() + "\n";
            (key(current.terms[i].term.as_str()), block)
        })
        .collect();
    let mut summary = Summary::default();
    for term in &changes.remove {
        let at = blocks
            .iter()
            .position(|(k, _)| *k == key(term.as_str()))
            .ok_or_else(|| {
                format!(
                    "remove names {}, which the glossary doesn't have",
                    term.as_str()
                )
            })?;
        blocks.remove(at);
        summary.removed.push(term.as_str().to_owned());
    }
    for entry in &changes.terms {
        let block = entry_block(entry);
        match blocks
            .iter()
            .position(|(k, _)| *k == key(entry.term.as_str()))
        {
            Some(at) => {
                blocks[at].1 = block;
                summary.changed.push(entry.term.as_str().to_owned());
            }
            None => {
                blocks.push((key(entry.term.as_str()), block));
                summary.added.push(entry.term.as_str().to_owned());
            }
        }
    }
    let body: Vec<String> = blocks.into_iter().map(|(_, block)| block).collect();
    let mut out = header;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.contains("terms:") {
        out.push_str("terms:\n");
    }
    out.push_str(&body.join("\n"));
    Ok((out, summary))
}

/// The glossary text parsed by `crate::parse`, with errors prefixed by `FILE`.
pub fn decode(text: &str) -> Result<Glossary, String> {
    crate::parse(text).map_err(|e| format!("{FILE}: {e}"))
}

/// An entry as a block in the glossary's own style: double-quoted strings, flow lists, and a
/// folded definition wrapped at 96 columns.
pub fn entry_block(entry: &Entry) -> String {
    let quote = |text: &str| serde_json::to_string(text).expect("a string always serialises");
    let list = |items: &mut dyn Iterator<Item = &str>| {
        let quoted: Vec<String> = items.map(quote).collect();
        format!("[{}]", quoted.join(", "))
    };
    let mut out = format!("  - term: {}\n", quote(entry.term.as_str()));
    if !entry.aliases.is_empty() {
        out.push_str(&format!(
            "    aliases: {}\n",
            list(&mut entry.aliases.iter().map(Line::as_str))
        ));
    }
    out.push_str("    definition: >-\n");
    let mut line = String::new();
    for word in entry.definition.split_whitespace() {
        if !line.is_empty() && 6 + line.len() + 1 + word.len() > 96 {
            out.push_str(&format!("      {line}\n"));
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    out.push_str(&format!("      {line}\n"));
    let kind = match entry.kind {
        glossary::TermKind::Domain => "domain",
        glossary::TermKind::Project => "project",
    };
    out.push_str(&format!("    kind: {}\n", quote(kind)));
    for (name, items) in [
        ("see", &entry.see),
        ("not", &entry.not),
        ("replaces", &entry.replaces),
    ] {
        if !items.is_empty() && name != "replaces" {
            out.push_str(&format!(
                "    {name}: {}\n",
                list(&mut items.iter().map(Line::as_str))
            ));
        }
    }
    for (name, items) in [("refs", &entry.refs), ("symbols", &entry.symbols)] {
        if !items.is_empty() {
            out.push_str(&format!(
                "    {name}: {}\n",
                list(&mut items.iter().map(String::as_str))
            ));
        }
    }
    if !entry.replaces.is_empty() {
        out.push_str(&format!(
            "    replaces: {}\n",
            list(&mut entry.replaces.iter().map(Line::as_str))
        ));
    }
    out
}

/// The PR title built from what the changes did.
pub fn title(summary: &Summary) -> String {
    let mut parts = Vec::new();
    for (verb, terms) in [
        ("add", &summary.added),
        ("change", &summary.changed),
        ("remove", &summary.removed),
    ] {
        if !terms.is_empty() {
            parts.push(format!("{verb} {}", terms.join(", ")));
        }
    }
    format!("docs(agents): glossary: {}", parts.join("; "))
}

/// The PR body: the marker, what changed, and the source.
pub fn body(summary: &Summary, source: &str) -> String {
    let mut out = format!(
        "{MARKER}\nGlossary changes, proposed by `mintswarm-runner tool glossary propose`.\n\n"
    );
    for (label, terms) in [
        ("Adds", &summary.added),
        ("Changes", &summary.changed),
        ("Removes", &summary.removed),
    ] {
        if !terms.is_empty() {
            let quoted: Vec<String> = terms.iter().map(|t| format!("`{t}`")).collect();
            out.push_str(&format!("- **{label}:** {}\n", quoted.join(", ")));
        }
    }
    out.push_str(&format!("\nSource: {source}\n"));
    out
}
