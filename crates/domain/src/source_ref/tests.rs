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

/// A fixed-seed generator of texts with random characters around the `www.` and scheme
/// prefixes: Unicode whitespace, every C0 control byte, case variants and doubtful domains.
fn prefix_texts(count: usize) -> Vec<String> {
    let mut around: Vec<String> = [
        "", "a", "Z", "1", ",", "\"", "(", ")", "*", "_", "~", " ", "/", ".", "-", "@", "é", "[",
        "]", "<", ">", "`", "#", "'", "!", "|", "\\", "&", ":", ";", "?", "\n\n", "> ", "&amp;",
        "\u{85}", "\u{a0}", "\u{1680}", "\u{2000}", "\u{2028}", "\u{2029}", "\u{202f}", "\u{205f}",
        "\u{3000}", "\u{feff}", "\u{7f}",
    ]
    .map(str::to_owned)
    .to_vec();
    around.extend((0u8..0x20).map(|b| char::from(b).to_string()));
    // Raw HTML around the text, and characters written with escapes or character references.
    around.extend(
        [
            "<div>\n",
            "\n</div>",
            "<td>",
            "</td>",
            "<details>\n",
            "<span>",
            "\\#",
            "&#35;",
            "&num;",
            "&#x23;",
            "\\/",
            "&#47;",
            "&sol;",
            "\\-",
            "&#45;",
            "&#49;",
            "&#71;",
            "&#111;",
            "&#104;",
            "&#119;",
            "&period;",
            "&lpar;",
            "&NewLine;",
            "&fjlig;",
        ]
        .map(str::to_owned),
    );
    let prefixes = [
        "www.",
        "WWW.",
        "Www.",
        "wWw.",
        "https://",
        "http://",
        "HTTPS://",
        "hTtP://",
        "ftp://",
        "github.com/",
    ];
    let domains = [
        "exé_x.com",
        "example.comé_x",
        "example.comé.a_b",
        "ex.co.uké_k",
        "exämple.com",
        "example.com€_x",
        "example.com\u{200b}_x",
        "example.com\u{ad}_x",
        "a_b.example.com",
        "x.a_b",
        "",
        "example.com",
        "a",
        "x_y.z",
        "a.b_c",
        "-x.com",
        ".x.com",
        "_x.com",
        "-",
        "é.com",
        "github.com",
        "github.com/owner/source/issues/1",
        "owner/source#1",
    ];
    let tails = [
        "&#35;1",
        "\\#1",
        "GH\\-1",
        "&#71;H-1",
        "owner&#47;source#1",
        "owner\\/source#1",
        "[x](https://github.com/owner/source/issues/&#49;)",
        "#1",
        "GH-1",
        "gh-2",
        "owner/source#1",
        "/x,#1",
        "(#1)",
        "*#1*",
        "",
        "owner/fork#5",
        "https://github.com/owner/source/issues/3",
        "[x](https://github.com/owner/source/pull/4)",
        "<https://github.com/owner/source/pull/6>",
    ];
    let mut seed: u64 = 1188;
    let mut pick = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        usize::try_from(seed >> 33).unwrap() % n
    };
    (0..count)
        .map(|_| {
            let mut text = String::new();
            for _ in 0..pick(3) + 1 {
                // Some segments sit in raw HTML, in a list item or a block quote too.
                let wrap = [
                    "",
                    "",
                    "",
                    "",
                    "<div>\n",
                    "<td>",
                    "<details>\n",
                    "- <div>\n  ",
                    "1. <details>\n   ",
                    "> - <div>\n>   ",
                    "+ <p>\n  ",
                ][pick(11)];
                text.push_str(wrap);
                text.push_str(&around[pick(around.len())]);
                text.push_str(prefixes[pick(prefixes.len())]);
                text.push_str(domains[pick(domains.len())]);
                text.push_str(&around[pick(around.len())]);
                text.push_str(&around[pick(around.len())]);
                text.push_str(tails[pick(tails.len())]);
                text.push_str(&around[pick(around.len())]);
                if !wrap.is_empty() {
                    text.push_str("\n\n");
                }
            }
            text
        })
        .collect()
}

/// Asserts that every bare number `Drop` leaves on the source landing, read as rendered on a
/// Markdown surface, lies outside raw HTML in a run that certainly starts an autolink: a
/// lower-case `www.` after the start, ASCII whitespace or one of `*`, `_`, `~` and `(`, or an
/// http(s) scheme not after an ASCII letter, each followed by an ASCII-only host that starts
/// with a letter or digit and has no `_` in its last two labels.
fn assert_bare_numbers_in_autolinks(out: &str, markdown: bool) {
    // On a Markdown surface the check reads the text as GitHub renders it, and nothing in raw
    // HTML is autolinked.
    let (text, spans) = if markdown {
        decode(out)
    } else {
        (out.to_owned(), (0..out.len()).map(|k| k..k + 1).collect())
    };
    let raw_html = if markdown { html(out) } else { Vec::new() };
    let chars: Vec<char> = text.chars().collect();
    let in_html: Vec<bool> = text
        .char_indices()
        .map(|(k, _)| raw_html.get(spans[k].start) == Some(&true))
        .collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    for i in 0..chars.len() {
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let gh = chars
            .get(i..i + 3)
            .is_some_and(|head| head.iter().collect::<String>().eq_ignore_ascii_case("gh-"));
        let (digits_at, boundary) = if chars[i] == '#' {
            (
                i + 1,
                prev.is_none_or(|p| !(word(p) || matches!(p, '&' | '/' | '#'))),
            )
        } else if gh {
            (i + 3, prev.is_none_or(|p| !word(p)))
        } else {
            continue;
        };
        let digits = chars[digits_at..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count();
        let ends = chars.get(digits_at + digits).is_none_or(|c| !word(*c));
        if !boundary || digits == 0 || !ends {
            continue;
        }
        let start = (0..i)
            .rev()
            .find(|k| {
                let c = chars[*k];
                c.is_whitespace() || c.is_control() || "<>`\"'|\\".contains(c)
            })
            .map_or(0, |k| k + 1);
        let certain = !in_html[i]
            && (start..i).any(|k| {
                let rest: String = chars[k..digits_at + digits].iter().collect();
                let before = k.checked_sub(1).map(|p| chars[p]);
                // The host after a prefix of `n` bytes, as `check_domain` reads it: ASCII only,
                // starting with a letter or digit, with no `_` in its last two labels.
                let alnum = |n: usize| {
                    let host: String = rest[n..]
                        .chars()
                        .take_while(|c| {
                            !(c.is_whitespace()
                                || c.is_control()
                                || (c.is_ascii_punctuation() && !matches!(c, '.' | '-' | '_')))
                        })
                        .collect();
                    host.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && host.is_ascii()
                        && !host
                            .split('.')
                            .rev()
                            .take(2)
                            .any(|label| label.contains('_'))
                };
                let www = rest.starts_with("www.")
                    && alnum(4)
                    && before.is_none_or(|c| {
                        matches!(
                            c,
                            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '*' | '_' | '~' | '('
                        )
                    });
                let lower = rest.to_ascii_lowercase();
                let scheme = ["http://", "https://"].iter().any(|scheme| {
                    lower.starts_with(scheme)
                        && alnum(scheme.len())
                        && before.is_none_or(|c| !c.is_ascii_alphabetic())
                });
                www || scheme
            });
        assert!(
            certain,
            "a bare number outside an autolink at {i} in {out:?}"
        );
    }
}

#[test]
fn prefix_noise_keeps_neutralising_sound() {
    for text in prefix_texts(1500) {
        for landing in landings() {
            for surface in [Surface::CommitMessage, Surface::IssueText] {
                for mode in [NeutraliserMode::Drop, NeutraliserMode::Span] {
                    let once = neutralise_in(mode, &text, surface, &landing, &refs());
                    let twice = neutralise_in(mode, once.as_str(), surface, &landing, &refs());
                    assert_eq!(once, twice, "{mode:?} {landing} {surface:?} {text:?}");
                    let left = find_in(mode, once.as_str(), surface, &landing, &refs());
                    assert!(
                        left.iter().all(|finding| !finding.forbidden),
                        "{mode:?} {landing} {surface:?} {text:?} gave {once:?}: {left:?}"
                    );
                    if mode == NeutraliserMode::Drop && landing == locator("owner/source") {
                        let markdown = surface == Surface::IssueText;
                        assert_bare_numbers_in_autolinks(once.as_str(), markdown);
                    }
                }
            }
        }
    }
}
