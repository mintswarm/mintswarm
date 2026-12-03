//! The neutraliser under the modes `mode_for` gives: every surface drops its source references,
//! a fork qualifies bare numbers on the surfaces that travel upstream, and every other byte is
//! kept.

#![cfg(test)]

use mintswarm_domain::source_ref::{
    DROP_MARKER, FindingKind, NeutraliserMode, RepoLocator, SourceRefs, SourceRepo, Surface, find,
    mode_for, neutralise,
};

fn locator(text: &str) -> RepoLocator {
    RepoLocator::parse(text).unwrap()
}

/// One source, `owner/source`, with one fork, `owner/fork`.
fn refs() -> SourceRefs {
    SourceRefs::new(vec![SourceRepo {
        locator: locator("owner/source"),
        forks: vec![locator("owner/fork")],
    }])
}

/// The source itself, its fork, and a repository that is neither.
fn landings() -> [RepoLocator; 3] {
    [
        locator("owner/source"),
        locator("owner/fork"),
        locator("owner/other"),
    ]
}

const COMMIT_SURFACES: [Surface; 3] = [
    Surface::CommitMessage,
    Surface::SquashTitle,
    Surface::SquashMessage,
];

/// Texts that hold source references in every covered form and context.
const CORPUS: &[&str] = &[
    "See owner/source#12 for details.",
    "A [link](https://github.com/owner/source/issues/5) here.",
    "An image ![shot](https://github.com/owner/source/pull/6 \"title\").",
    "Autolink <https://github.com/owner/source/pull/7>.",
    "- [ ] owner/source#8 task\n- [x] done https://github.com/owner/source/issues/9\n",
    "Inline `owner/source#10` and `https://github.com/owner/source/issues/11`.",
    "```\nowner/source#12\nhttps://github.com/owner/source/pull/13\n```\n",
    "~~~\n[x](https://github.com/owner/source/issues/14)\n~~~\n",
    "<!-- owner/source#15 -->\n",
    "<a href=\"https://github.com/owner/source/issues/16\">x</a>\n",
    "## Heading owner/source#17\n> quoted https://github.com/owner/source/issues/18\n",
    "| a | b |\n| - | - |\n| owner/source#19 | `x` |\n",
    "a | b\n--|--\nhttps://github.com/owner/source/pull/20 | y\n",
    "http://github.com/owner/source/issues/21 HTTPS://GitHub.com/Owner/Source/Issues/22",
    "www.github.com/owner/source/pull/23 and https://www.github.com/owner/source/pull/24/files",
    "https://github.com/owner/source/issues/25?x=1 or (https://github.com/owner/source/issues/26#issuecomment-1).",
    "Mixed Owner/Source#27, OWNER/SOURCE#28 and https://en.wikipedia.org/wiki/Foo_(bar)#1.",
    "a ` owner/source#29 after an unmatched backtick\n",
    "[https://github.com/owner/source/issues/30](https://github.com/owner/source/issues/30)\n",
    "[`owner/source#31`](<https://github.com/owner/source/pull/31> 'title')\n",
    "Chained owner/source#32#33, and owner/source#34.\n",
    "Scheme-less github.com/owner/source/issues/35 and x\\https://github.com/owner/source/pull/36\\|",
    "www.,owner/source#40",
    "https://,owner/source#41",
    "https://**owner/source#42**",
    "www.(owner/source#43)",
    "see github.com/x,owner/source#44",
    "github.com/foo...owner/source#45",
    "https://,https://github.com/owner/source/issues/46",
    "www.,https://github.com/owner/source/issues/47",
    "www.(https://github.com/owner/source/pull/48)",
    "https://**https://github.com/owner/source/issues/49**",
    "www.,[x](https://github.com/owner/source/issues/50)",
    "Spread [over\nlines](https://github.com/owner/source/issues/37) and GH-38https://github.com/owner/source/pull/39",
];

/// Texts whose source references are written with escapes, character references or percent
/// encoding: they show as references only when rendered as Markdown.
const RENDERED: &[&str] = &[
    "owner/source\\#51 owner\\/source#52 owner/source&#35;53 owner&#47;source#54",
    "owner&sol;source#55 and &#111;wner/source#56",
    "[x](https://github.com/owner/source/issues\\/57) [y](https://github.com/owner&#47;source/issues/58)",
    "[x](https://github.com&sol;owner/source/issues/59) [y](https://github.com/owner/source/issues/&#54;&#48;)",
    "<a href=\"https://github.com/owner/source/issues/&#54;&#49;\">x</a>",
    "[x](https://github.com/owner/%73ource/issues/62)",
];

/// Texts with no source reference.
const PLAIN: &[&str] = &[
    "",
    "Nothing to see here.\n",
    "owner/other#1 and owner/fork#2 and https://github.com/owner/other/issues/3",
    "https://github.com/owner/other/pull/4 and https://example.com/page#12",
    "https://en.wikipedia.org/wiki/Foo_(bar)#1",
    "(www.example.com/x,#1)",
    "www.example.com/x,#1 and\twww.example.com/x,GH-1",
    "https://example.com/x,#1 and 1https://example.com/x,#2",
    "*www.example.com/x,#1*",
    "&#123; and page#1 and a/#2\n",
    "# 1 heading\n\n## Title\n",
    "| a | b |\n| - | - |\n| `x` | y |\n\nc | d\n--|--\ne | f\n",
    "a ` stray backtick\n\n```\ncode\n```\n",
    "<!-- a comment -->\n- [ ] task\n> quote\n",
    "Text with CRLF\r\nlines\r\n",
    "[a link](https://example.com/owner/source/issues/1) and <https://example.com>",
];

#[test]
fn mode_for_is_drop_on_every_surface() {
    for surface in Surface::ALL {
        assert_eq!(mode_for(surface), NeutraliserMode::Drop, "{surface:?}");
    }
}

#[test]
fn drop_leaves_no_source_reference() {
    for landing in landings() {
        for surface in Surface::ALL {
            let rendered = RENDERED
                .iter()
                .filter(|_| MARKDOWN_SURFACES.contains(&surface));
            for text in CORPUS.iter().chain(rendered) {
                let out = neutralise(text, surface, &landing, &refs());
                let lower = out.as_str().to_ascii_lowercase();
                for leak in [
                    "owner/source#",
                    "github.com/owner/source/issues/",
                    "github.com/owner/source/pull/",
                ] {
                    assert!(!lower.contains(leak), "{surface:?} {text:?} gave {out:?}");
                }
                assert!(out.as_str().contains(DROP_MARKER), "{text:?}");
                let left = find(out.as_str(), surface, &landing, &refs());
                assert!(
                    left.iter()
                        .all(|finding| finding.kind != FindingKind::SourceReference),
                    "{surface:?} {text:?} gave {out:?}: {left:?}"
                );
            }
        }
    }
}

#[test]
fn drop_rewrites_each_form() {
    let source = locator("owner/source");
    let cases = [
        ("See owner/source#12.", "See (source reference removed)."),
        (
            "A [link](https://github.com/owner/source/issues/5) here.",
            "A link (source reference removed) here.",
        ),
        (
            "An image ![shot](https://github.com/owner/source/pull/6 \"t\").",
            "An image shot (source reference removed).",
        ),
        (
            "<https://github.com/owner/source/pull/7>.",
            "(source reference removed).",
        ),
        ("`owner/source#10` x", "`(source reference removed)` x"),
        (
            "(https://github.com/owner/source/issues/26#issuecomment-1).",
            "((source reference removed)).",
        ),
        (
            "https://en.wikipedia.org/wiki/Foo_(bar)#1 and #2",
            "https://en.wikipedia.org/wiki/Foo_(bar)#1 and (source reference removed)",
        ),
        (
            "[https://github.com/owner/source/issues/30](https://github.com/owner/source/issues/30)",
            "(source reference removed) (source reference removed)",
        ),
        (
            "<https://github.com/owner/source/issues/1),#2>",
            "<(source reference removed)),(source reference removed)>",
        ),
        (
            "owner/source#32#33",
            "(source reference removed)(source reference removed)",
        ),
    ];
    for (text, expected) in cases {
        for surface in Surface::ALL {
            let out = neutralise(text, surface, &source, &refs());
            assert_eq!(out.as_str(), expected, "{surface:?} {text:?}");
        }
    }
}

#[test]
fn bare_on_source_is_a_source_reference() {
    let source = locator("owner/source");
    let text = "Fixes #7, GH-7 and gh-7.";
    for surface in Surface::ALL {
        let findings = find(text, surface, &source, &refs());
        assert_eq!(findings.len(), 3, "{surface:?}");
        for finding in &findings {
            assert_eq!(finding.kind, FindingKind::SourceReference);
            assert_eq!(finding.item.repository, source);
            assert_eq!(finding.item.number, 7);
            assert!(finding.forbidden);
        }
        let out = neutralise(text, surface, &source, &refs());
        assert_eq!(
            out.as_str(),
            "Fixes (source reference removed), (source reference removed) and \
             (source reference removed).",
            "{surface:?}"
        );
    }
}

#[test]
fn fork_qualifies_bare_on_commit_surfaces() {
    let fork = locator("owner/fork");
    let text = "Fixes #7 and GH-8, `#9` too.\n\n```\n#10 GH-11\n```\n";
    for surface in Surface::ALL {
        let out = neutralise(text, surface, &fork, &refs());
        let expected = if COMMIT_SURFACES.contains(&surface) {
            "Fixes owner/fork#7 and owner/fork#8, `owner/fork#9` too.\n\n```\nowner/fork#10 \
             owner/fork#11\n```\n"
        } else {
            text
        };
        assert_eq!(out.as_str(), expected, "{surface:?}");
    }
}

#[test]
fn fork_find_reports_unqualified_bare() {
    let fork = locator("owner/fork");
    for surface in Surface::ALL {
        for text in ["see #7", "see GH-7"] {
            let findings = find(text, surface, &fork, &refs());
            if COMMIT_SURFACES.contains(&surface) {
                assert_eq!(findings.len(), 1, "{surface:?} {text:?}");
                assert_eq!(findings[0].kind, FindingKind::UnqualifiedBare);
                assert_eq!(findings[0].range, 4..text.len());
                assert_eq!(findings[0].item.repository, fork);
                assert!(findings[0].forbidden);
            } else {
                assert!(findings.is_empty(), "{surface:?} {text:?}");
            }
        }
        assert!(find("see owner/fork#7", surface, &fork, &refs()).is_empty());
    }
}

#[test]
fn bare_on_unrelated_landing_is_untouched() {
    let other = locator("owner/other");
    let text = "Fixes #7 and GH-8, `#9`.";
    for surface in Surface::ALL {
        assert!(
            find(text, surface, &other, &refs()).is_empty(),
            "{surface:?}"
        );
        assert_eq!(neutralise(text, surface, &other, &refs()).as_str(), text);
    }
}

#[test]
fn non_source_text_is_byte_identical() {
    for landing in landings() {
        for surface in Surface::ALL {
            for text in PLAIN {
                let out = neutralise(text, surface, &landing, &refs());
                assert_eq!(
                    out.as_str().as_bytes(),
                    text.as_bytes(),
                    "{landing} {surface:?}"
                );
                assert!(find(text, surface, &landing, &refs()).is_empty());
            }
        }
    }
    let text = "owner/source#1 and #2";
    let none = SourceRefs::empty();
    let landing = locator("owner/source");
    assert_eq!(
        neutralise(text, Surface::IssueText, &landing, &none).as_str(),
        text
    );
}

#[test]
fn drop_is_idempotent() {
    for landing in landings() {
        for surface in Surface::ALL {
            for text in CORPUS.iter().chain(RENDERED).chain(PLAIN) {
                let once = neutralise(text, surface, &landing, &refs());
                let twice = neutralise(once.as_str(), surface, &landing, &refs());
                assert_eq!(once, twice, "{landing} {surface:?} {text:?}");
                let left = find(once.as_str(), surface, &landing, &refs());
                assert!(
                    left.iter().all(|finding| !finding.forbidden),
                    "{landing} {surface:?} {text:?}: {left:?}"
                );
            }
        }
    }
}

#[test]
fn locators_compare_in_lower_case() {
    assert_eq!(locator("Owner/Source"), locator("owner/source"));
    assert_eq!(locator("Owner/Source").to_string(), "Owner/Source");
    assert_eq!(locator("a-b/c.d_e").owner(), "a-b");
    assert_eq!(locator("a-b/c.d_e").name(), "c.d_e");
    assert!(RepoLocator::parse("owner").is_err());
    assert!(RepoLocator::parse("own_er/repo").is_err());
    assert!(RepoLocator::parse("owner/re po").is_err());
    assert!(RepoLocator::parse("/repo").is_err());
}

#[test]
fn bare_numbers_in_tokens_github_does_not_autolink_are_rewritten() {
    // Each text around a bare number, where cmark-gfm autolinks nothing that would hold it.
    let mut before: Vec<String> = [
        "www.,",
        "https://,",
        "a,www.example.com/x,",
        "\"www.example.com/x,",
        "xhttps://example.com/x,",
        "ahttp://example.com/x,",
        // `www.` is matched in lower case only.
        "WWW.example.com/x,",
        "Www.example.com/x,",
        "wWw.example.com/x,",
        "a WWW.example.com/x,",
        // A domain starts with an ASCII letter or digit.
        "https://-example.com/x,",
        "https://.example.com/x,",
        "https://_a.example.com/x,",
        "http://-/x,",
        "HTTPS://-x/x,",
        // A qualified reference to no source does not hide a bare number inside it.
        "github.com/a.-",
        "x 1/-",
        // A domain with a non-ASCII host character is in doubt.
        "https://example.comé_x/x,",
        "https://example.comé.a_b/x,",
        "https://example.com€_x/x,",
        "https://example.com😀_/x,",
        "https://example.com©.b_c/x,",
        "https://example.com\u{300}_x/x,",
        "https://example.com٣_x/x,",
        "https://example.com\u{200b}_x/x,",
        "https://example.com\u{ad}_x/x,",
        "https://exé_x.com/x,",
        "HTTP://exé_x.com/x,",
        "https://ex.co.uké_k/x,",
        "www.example.comé_x/x,",
        "www.exé_x.com/x,",
        "(www.exé_x.com/x,{n})",
        "https://exämple.com/x,",
        "https://example.com\u{1}.a_b/x,",
        "https://example.com\u{80}_x/x,",
        // A vertical tab ends the link.
        "https://example.com/x\u{0b}",
        "https://example.com/x\u{0b},",
    ]
    .map(str::to_owned)
    .to_vec();
    // Only ASCII whitespace before `www.` lets it be autolinked.
    for space in [
        '\u{85}', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2003}', '\u{200a}', '\u{2028}', '\u{2029}',
        '\u{202f}', '\u{205f}', '\u{3000}',
    ] {
        before.push(format!("a{space}www.example.com/x,"));
    }
    let source = locator("owner/source");
    let fork = locator("owner/fork");
    // The number goes at `{n}`, or at the end.
    let place = |text: &str, number: &str| match text.contains("{n}") {
        true => text.replace("{n}", number),
        false => format!("{text}{number}"),
    };
    for prefix in &before {
        for bare in ["#1", "GH-1"] {
            let text = place(prefix, bare);
            for surface in Surface::ALL {
                let findings = find(&text, surface, &source, &refs());
                assert_eq!(findings.len(), 1, "{text:?}");
                assert_eq!(findings[0].kind, FindingKind::SourceReference);
                assert!(findings[0].forbidden);
                let out = neutralise(&text, surface, &source, &refs());
                assert_eq!(out.as_str(), place(prefix, DROP_MARKER), "{surface:?}");
                assert_eq!(neutralise(out.as_str(), surface, &source, &refs()), out);
            }
            for surface in COMMIT_SURFACES {
                let findings = find(&text, surface, &fork, &refs());
                assert_eq!(findings.len(), 1, "{text:?}");
                assert_eq!(findings[0].kind, FindingKind::UnqualifiedBare);
                assert!(findings[0].forbidden);
                let out = neutralise(&text, surface, &fork, &refs());
                assert_eq!(out.as_str(), place(prefix, "owner/fork#1"), "{surface:?}");
                assert_eq!(neutralise(out.as_str(), surface, &fork, &refs()), out);
            }
        }
    }
}

#[test]
fn references_in_tokens_github_does_not_autolink_are_dropped() {
    let cases = [
        ("www.,owner/source#1", "www.,(source reference removed)"),
        (
            "https://,owner/source#1",
            "https://,(source reference removed)",
        ),
        (
            "https://**owner/source#1**",
            "https://**(source reference removed)**",
        ),
        ("www.(owner/source#1)", "www.((source reference removed))"),
        (
            "see github.com/x,owner/source#1",
            "see github.com/x,(source reference removed)",
        ),
        (
            "github.com/foo...owner/source#1",
            "github.com/foo...(source reference removed)",
        ),
        (
            "https://,https://github.com/owner/source/issues/1",
            "https://,(source reference removed)",
        ),
        (
            "www.,https://github.com/owner/source/issues/1",
            "www.,(source reference removed)",
        ),
        (
            "www.(https://github.com/owner/source/pull/1)",
            "www.((source reference removed))",
        ),
        (
            "https://**https://github.com/owner/source/issues/1**",
            "https://**(source reference removed)**",
        ),
        (
            "www.,[x](https://github.com/owner/source/issues/1)",
            "www.,x (source reference removed)",
        ),
    ];
    for landing in landings() {
        for surface in Surface::ALL {
            for (text, expected) in cases {
                let findings = find(text, surface, &landing, &refs());
                assert_eq!(findings.len(), 1, "{text:?}");
                assert_eq!(findings[0].kind, FindingKind::SourceReference);
                assert!(findings[0].forbidden);
                let out = neutralise(text, surface, &landing, &refs());
                assert_eq!(out.as_str(), expected, "{landing} {surface:?}");
            }
        }
    }
}

const MARKDOWN_SURFACES: [Surface; 4] = [
    Surface::IssueText,
    Surface::CommentText,
    Surface::PrText,
    Surface::Artefact,
];

/// Asserts that on every Markdown surface `text` gives one forbidden finding of `kind` and
/// comes out as `expected`, stable on a second pass.
fn assert_rendered(text: &str, landing: &RepoLocator, kind: FindingKind, expected: &str) {
    for surface in MARKDOWN_SURFACES {
        let findings = find(text, surface, landing, &refs());
        assert_eq!(findings.len(), 1, "{surface:?} {text:?}: {findings:?}");
        assert_eq!(findings[0].kind, kind, "{text:?}");
        assert!(findings[0].forbidden);
        let out = neutralise(text, surface, landing, &refs());
        assert_eq!(out.as_str(), expected, "{surface:?} {text:?}");
        assert_eq!(neutralise(out.as_str(), surface, landing, &refs()), out);
    }
}

#[test]
fn bare_numbers_in_raw_html_are_rewritten() {
    let source = locator("owner/source");
    let m = DROP_MARKER;
    for (text, expected) in [
        (
            "<div>\nhttps://example.com/x,#1\n</div>".to_owned(),
            format!("<div>\nhttps://example.com/x,{m}\n</div>"),
        ),
        (
            "<div>\n(www.example.com/x,#1)\n</div>".to_owned(),
            format!("<div>\n(www.example.com/x,{m})\n</div>"),
        ),
        (
            "<div>https://example.com/x,#1</div>".to_owned(),
            format!("<div>https://example.com/x,{m}</div>"),
        ),
        (
            "<table><tr><td>https://example.com/x,#1</td></tr></table>".to_owned(),
            format!("<table><tr><td>https://example.com/x,{m}</td></tr></table>"),
        ),
        (
            "<details>\nhttps://example.com/x,GH-1\n</details>".to_owned(),
            format!("<details>\nhttps://example.com/x,{m}\n</details>"),
        ),
        (
            "- <div>\n  https://example.com/x,#1\n  </div>".to_owned(),
            format!("- <div>\n  https://example.com/x,{m}\n  </div>"),
        ),
        (
            "1. <details>\n   https://example.com/x,#1\n   </details>".to_owned(),
            format!("1. <details>\n   https://example.com/x,{m}\n   </details>"),
        ),
        (
            "* <table>\n  (www.example.com/x,#1)\n".to_owned(),
            format!("* <table>\n  (www.example.com/x,{m})\n"),
        ),
        (
            "> - <div>\n>   https://example.com/x,GH-1\n".to_owned(),
            format!("> - <div>\n>   https://example.com/x,{m}\n"),
        ),
        (
            "+ <p>\n  https://example.com/x,#1".to_owned(),
            format!("+ <p>\n  https://example.com/x,{m}"),
        ),
    ] {
        assert_rendered(&text, &source, FindingKind::SourceReference, &expected);
    }
    // Outside raw HTML the autolink still holds the number.
    let text = "https://example.com/x,#1";
    assert!(find(text, Surface::IssueText, &source, &refs()).is_empty());
}

#[test]
fn escaped_and_encoded_references_are_rewritten() {
    let source = locator("owner/source");
    let other = locator("owner/other");
    let m = DROP_MARKER;
    for (text, expected) in [
        ("&#35;1", m.to_owned()),
        ("a &#35;1", format!("a {m}")),
        ("&num;1", m.to_owned()),
        ("&#x23;1", m.to_owned()),
        ("#&#49;", m.to_owned()),
        ("&#71;H-1", m.to_owned()),
        ("GH\\-1", m.to_owned()),
        (
            "https://example.com/x,&#35;1",
            format!("https://example.com/x,{m}"),
        ),
    ] {
        assert_rendered(text, &source, FindingKind::SourceReference, &expected);
    }
    for text in [
        "owner/source\\#1",
        "owner\\/source#1",
        "owner/source&#35;1",
        "owner&#47;source#1",
        "owner&sol;source#1",
        "&#111;wner/source#1",
    ] {
        assert_rendered(text, &other, FindingKind::SourceReference, m);
    }
    for (text, expected) in [
        (
            "[x](https://github.com/owner/source/issues\\/1)",
            format!("x {m}"),
        ),
        (
            "[x](https://github.com/owner&#47;source/issues/1)",
            format!("x {m}"),
        ),
        (
            "[x](https://github.com&sol;owner/source/issues/1)",
            format!("x {m}"),
        ),
        (
            "[x](https://github.com/owner/source/issues/&#49;)",
            format!("x {m}"),
        ),
        (
            "<a href=\"https://github.com/owner/source/issues/&#49;\">x</a>",
            format!("<a href=\"{m}\">x</a>"),
        ),
        (
            "[x](https://github.com/owner/%73ource/issues/1)",
            format!("x {m}"),
        ),
    ] {
        assert_rendered(text, &other, FindingKind::SourceReference, &expected);
    }
    // On a fork's Markdown surfaces bare numbers are its own; commit texts are read as written.
    let fork = locator("owner/fork");
    for surface in COMMIT_SURFACES {
        assert!(find("&#35;1", surface, &fork, &refs()).is_empty());
        assert!(find("&#35;1", surface, &source, &refs()).is_empty());
    }
    // An escape keeps its bytes when nothing it spells is a reference.
    let text = "a \\# b &amp; c &#35;x";
    for surface in Surface::ALL {
        assert_eq!(neutralise(text, surface, &source, &refs()).as_str(), text);
    }
}

#[test]
fn fj_ligature_references_are_rewritten() {
    let refs = SourceRefs::new(vec![SourceRepo {
        locator: locator("fjord/fjx"),
        forks: Vec::new(),
    }]);
    let other = locator("owner/other");
    let m = DROP_MARKER;
    for (text, expected) in [
        ("&fjlig;ord/fjx#1", m.to_owned()),
        ("fjord/&fjlig;x#1", m.to_owned()),
        ("https://github.com/&fjlig;ord/fjx/issues/1", m.to_owned()),
        (
            "[x](https://github.com/fjord/&fjlig;x/pull/2)",
            format!("x {m}"),
        ),
    ] {
        for surface in MARKDOWN_SURFACES {
            let findings = find(text, surface, &other, &refs);
            assert_eq!(findings.len(), 1, "{surface:?} {text:?}");
            assert!(findings[0].forbidden);
            let out = neutralise(text, surface, &other, &refs);
            assert_eq!(out.as_str(), expected, "{surface:?} {text:?}");
            assert_eq!(neutralise(out.as_str(), surface, &other, &refs), out);
        }
    }
}
