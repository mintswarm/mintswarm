//! Every figure definition's rustdoc states its definition, numerator, denominator, attribution,
//! window and source facts, each as a labelled bullet.

/// The figure modules, by name.
const SOURCES: [(&str, &str); 6] = [
    ("tokens", include_str!("../../src/metrics/tokens.rs")),
    ("rounds", include_str!("../../src/metrics/rounds.rs")),
    (
        "tool_calls",
        include_str!("../../src/metrics/tool_calls.rs"),
    ),
    ("autonomy", include_str!("../../src/metrics/autonomy.rs")),
    (
        "confidence",
        include_str!("../../src/metrics/confidence.rs"),
    ),
    ("time", include_str!("../../src/metrics/time.rs")),
];

/// The bullets each definition's rustdoc holds.
const LABELS: [&str; 6] = [
    "/// - **Definition:**",
    "/// - **Numerator:**",
    "/// - **Denominator:**",
    "/// - **Attribution:**",
    "/// - **Window:**",
    "/// - **Source facts:**",
];

/// The types implementing `Definition` in `source`, each with the labels its rustdoc lacks.
fn lacking(source: &str) -> Vec<(String, Vec<&'static str>)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    for line in &lines {
        let Some(name) = line
            .strip_prefix("impl Definition for ")
            .and_then(|rest| rest.strip_suffix(" {"))
        else {
            continue;
        };
        let declared = lines.iter().position(|l| {
            l.strip_prefix("pub struct ").is_some_and(|rest| {
                rest.strip_prefix(name)
                    .is_some_and(|r| r.starts_with([';', '(']))
            })
        });
        let doc: Vec<&str> = match declared {
            Some(at) => lines[..at]
                .iter()
                .rev()
                .take_while(|l| l.starts_with("///") || l.starts_with("#["))
                .copied()
                .collect(),
            None => Vec::new(),
        };
        let missing = LABELS
            .iter()
            .copied()
            .filter(|label| !doc.iter().any(|l| l.starts_with(label)))
            .collect();
        out.push((name.to_owned(), missing));
    }
    out
}

#[test]
fn every_definition_states_its_six_parts() {
    let mut found = 0;
    for (module, source) in SOURCES {
        let definitions = lacking(source);
        assert!(!definitions.is_empty(), "{module} defines no figure");
        for (name, missing) in definitions {
            assert!(missing.is_empty(), "{module}::{name} lacks {missing:?}");
            found += 1;
        }
    }
    assert_eq!(found, 29);
}

#[test]
fn a_removed_bullet_is_found() {
    let (_, source) = SOURCES[2];
    let cut = source.replace("/// - **Window:**", "/// - Window:");
    assert_eq!(
        lacking(&cut),
        [("UnparsedShare".to_owned(), vec!["/// - **Window:**"])]
    );
}
