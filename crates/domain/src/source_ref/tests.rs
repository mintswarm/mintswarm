//! The neutraliser forced into `Span`, which no public entry point reaches before the
//! verification report clears a surface.

use super::*;

fn locator(text: &str) -> RepoLocator {
    RepoLocator::parse(text).unwrap()
}

fn refs() -> SourceRefs {
    SourceRefs::new(vec![SourceRepo {
        locator: locator("owner/source"),
        forks: vec![locator("owner/fork")],
    }])
}

fn landings() -> [RepoLocator; 3] {
    [
        locator("owner/source"),
        locator("owner/fork"),
        locator("owner/other"),
    ]
}

fn span(text: &str) -> String {
    let landing = locator("owner/other");
    neutralise_in(
        NeutraliserMode::Span,
        text,
        Surface::IssueText,
        &landing,
        &refs(),
    )
    .into_string()
}

/// A backtick, spelled out so that the cases read as they are written.
const B: &str = "`";

/// References GitHub might render as text where the classifier cannot be sure of the pairing,
/// or inside a comment: each is replaced by the marker.
fn dropped() -> Vec<(String, String)> {
    let m = DROP_MARKER;
    vec![
        (format!("a {B} b owner/source#1"), format!("a {B} b {m}")),
        (format!("a ``b{B} owner/source#1"), format!("a ``b{B} {m}")),
        (
            format!("a {B} owner/source#1\n## Title {B}\n"),
            format!("a {B} {m}\n## Title {B}\n"),
        ),
        (
            format!("| a | b |\n| - | - |\n| x {B} y | owner/source#1 {B} |\n"),
            format!("| a | b |\n| - | - |\n| x {B} y | {m} {B} |\n"),
        ),
        (
            format!("a | b\n--|--\nx {B} owner/source#1 | y {B}\n"),
            format!("a | b\n--|--\nx {B} {m} | y {B}\n"),
        ),
        (
            format!("a {B} x\n- [ ] owner/source#1 {B}\n"),
            format!("a {B} x\n- [ ] {m} {B}\n"),
        ),
        (
            format!("a | {B}b{B} owner/source#1\n"),
            format!("a | {B}b{B} {m}\n"),
        ),
        (
            format!("a {B} x\n<span>owner/source#1 {B}\n"),
            format!("a {B} x\n<span>{m} {B}\n"),
        ),
        (
            format!("> a {B} x\nowner/source#1 {B}\n"),
            format!("> a {B} x\n{m} {B}\n"),
        ),
        (
            format!("a {B}\n> x{B} owner/source#1 {B}y{B}\n"),
            format!("a {B}\n> x{B} {m} {B}y{B}\n"),
        ),
        (
            "<!-- owner/source#1 -->\n".to_owned(),
            format!("<!-- {m} -->\n"),
        ),
        (
            "<!-- https://github.com/owner/source/issues/1-->\n".to_owned(),
            format!("<!-- {m}-->\n"),
        ),
        (
            format!("a {B} [x](https://github.com/owner/source/issues/1)\n"),
            format!("a {B} x {m}\n"),
        ),
    ]
}

/// References GitHub renders as text where the pairing is certain: each goes into a code span.
fn wrapped() -> Vec<(String, String)> {
    vec![
        (
            "See owner/source#1.".to_owned(),
            format!("See {B}owner/source#1{B}."),
        ),
        (
            format!("{B}a{B}owner/source#1{B}b{B}"),
            format!("{B}a{B} {B}owner/source#1{B} {B}b{B}"),
        ),
        (
            "a | b\n--|--\nowner/source#1 | y\n".to_owned(),
            format!("a | b\n--|--\n{B}owner/source#1{B} | y\n"),
        ),
        (
            format!("a {B} x\n\nowner/source#1 {B}y{B}\n"),
            format!("a {B} x\n\n{B}owner/source#1{B} {B}y{B}\n"),
        ),
        (
            "[https://github.com/owner/source/issues/1](https://github.com/owner/source/issues/1)"
                .to_owned(),
            format!(
                "{B}https://github.com/owner/source/issues/1{B} \
                 {B}https://github.com/owner/source/issues/1{B}"
            ),
        ),
        (
            "A [link](https://github.com/owner/source/pull/2 \"t\")`x`".to_owned(),
            format!("A link {B}https://github.com/owner/source/pull/2{B} {B}x{B}"),
        ),
        (
            format!("a {B}\nx{B} owner/source#1 {B}y{B}\n"),
            format!("a {B}\nx{B} {B}owner/source#1{B} {B}y{B}\n"),
        ),
        (
            "[## x](https://github.com/owner/source/pull/9)\n".to_owned(),
            format!("{B}https://github.com/owner/source/pull/9{B} ## x\n"),
        ),
        (
            "[x](https://github.com/owner/source/pull/9)y\n".to_owned(),
            format!("{B}https://github.com/owner/source/pull/9{B} x y\n"),
        ),
        (
            "<https://github.com/owner/source/pull/3>".to_owned(),
            format!("{B}<https://github.com/owner/source/pull/3>{B}"),
        ),
        (
            "a\\https://github.com/owner/source/pull/4".to_owned(),
            format!("a\\ {B}https://github.com/owner/source/pull/4{B}"),
        ),
    ]
}

/// References GitHub renders as code: left alone, and nothing forbidden.
fn untouched() -> Vec<String> {
    vec![
        format!("{B}[x](https://github.com/owner/source/issues/1){B}"),
        "```\n[x](https://github.com/owner/source/issues/1)\nowner/source#2\n```\n".to_owned(),
        format!("| a | b |\n| - | - |\n| {B}owner/source#1{B} | y |\n"),
        "a <!-- b\n```\nowner/source#1\n```\n".to_owned(),
        "    owner/source#1\n".to_owned(),
    ]
}

#[test]
fn surface_all_lists_every_variant() {
    for surface in Surface::ALL {
        // Adding a variant without listing it in `ALL` fails to compile here first.
        match surface {
            Surface::CommitMessage
            | Surface::SquashTitle
            | Surface::SquashMessage
            | Surface::IssueText
            | Surface::CommentText
            | Surface::PrText
            | Surface::Artefact => {}
        }
    }
    let mut all = Surface::ALL.to_vec();
    all.dedup();
    assert_eq!(all.len(), 7);
}

#[test]
fn span_drops_unsettled_and_commented_references() {
    for (text, expected) in dropped() {
        assert_eq!(span(&text), expected, "{text:?}");
    }
}

#[test]
fn span_wraps_settled_references() {
    for (text, expected) in wrapped() {
        assert_eq!(span(&text), expected, "{text:?}");
    }
}

#[test]
fn span_leaves_code_alone() {
    let landing = locator("owner/other");
    for text in untouched() {
        assert_eq!(span(&text), text);
        let findings = find_in(
            NeutraliserMode::Span,
            &text,
            Surface::IssueText,
            &landing,
            &refs(),
        );
        assert!(!findings.is_empty(), "{text:?}");
        assert!(
            findings.iter().all(|f| !f.forbidden),
            "{text:?}: {findings:?}"
        );
    }
}

#[test]
fn span_puts_references_in_code() {
    let texts: Vec<String> = dropped()
        .into_iter()
        .chain(wrapped())
        .map(|(text, _)| text)
        .chain(untouched())
        .collect();
    for landing in landings() {
        for surface in Surface::ALL {
            for text in &texts {
                let out = neutralise_in(NeutraliserMode::Span, text, surface, &landing, &refs());
                let out = out.as_str();
                let findings = find_in(NeutraliserMode::Span, out, surface, &landing, &refs());
                for finding in &findings {
                    if finding.kind == FindingKind::SourceReference {
                        assert_eq!(finding.class, Class::Code, "{text:?} gave {out:?}");
                    }
                }
                let classes = classify(out);
                for (at, _) in out.match_indices("](") {
                    let rest = &out[at + 2..];
                    let target = rest.trim_start_matches('<');
                    let source = target
                        .to_ascii_lowercase()
                        .starts_with("https://github.com/owner/source/");
                    let code = classes
                        .iter()
                        .any(|(range, class)| range.contains(&at) && *class == Class::Code);
                    assert!(!source || code, "{text:?} gave {out:?}");
                }
            }
        }
    }
}

#[test]
fn span_is_idempotent() {
    let texts: Vec<String> = dropped()
        .into_iter()
        .chain(wrapped())
        .map(|(text, _)| text)
        .chain(untouched())
        .chain(
            [
                "Fixes #7, GH-8 and owner/source#9.",
                "Chained owner/source#1#2 and `x`owner/source#3",
                "- [ ] owner/source#4\n> https://github.com/owner/source/pull/5\n",
                "plain | pipes owner/source#6",
                "",
            ]
            .map(str::to_owned),
        )
        .collect();
    for landing in landings() {
        for surface in Surface::ALL {
            for text in &texts {
                let mode = NeutraliserMode::Span;
                let once = neutralise_in(mode, text, surface, &landing, &refs());
                let twice = neutralise_in(mode, once.as_str(), surface, &landing, &refs());
                assert_eq!(once, twice, "{landing} {surface:?} {text:?}");
                let left = find_in(mode, once.as_str(), surface, &landing, &refs());
                assert!(
                    left.iter().all(|finding| !finding.forbidden),
                    "{landing} {surface:?} {text:?} gave {once:?}: {left:?}"
                );
            }
        }
    }
}
