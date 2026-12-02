//! The comment classifier: per language, a comment-only line is flagged, while a code line with
//! a trailing comment and a blank line are not; block comments go by whole lines; and the traps
//! (comment markers inside strings, heredocs and scalars) keep their state, shown by a
//! comment-only line after each.

use mintswarm_rules::landing_floor::comments::{comment_only, git_lines, line_count};

/// `C` marks a line expected to be comment-only, `N` one expected to count.
const C: bool = true;
const N: bool = false;

/// Asserts the flags `comment_only` gives for the lines, joined with `\n` and ended by one.
fn assert_flags(path: &str, lines: &[(bool, &str)]) {
    let text: String = lines.iter().map(|(_, line)| format!("{line}\n")).collect();
    let expected: Vec<bool> = lines.iter().map(|(flag, _)| *flag).collect();
    let flags = comment_only(path, &text).unwrap_or_else(|| panic!("{path} has a language"));
    for (number, ((flag, line), got)) in lines.iter().zip(&flags).enumerate() {
        assert_eq!(
            got,
            flag,
            "{path} line {} {line:?} should be {}",
            number + 1,
            if *flag { "comment-only" } else { "counted" }
        );
    }
    assert_eq!(flags, expected, "{path}");
}

// --- line model ---------------------------------------------------------------------------

#[test]
fn one_flag_per_git_line() {
    assert_eq!(comment_only("a.rs", "a\nb\n").map(|f| f.len()), Some(2));
    assert_eq!(comment_only("a.rs", "a\nb").map(|f| f.len()), Some(2));
    assert_eq!(comment_only("a.rs", ""), Some(Vec::new()));
    assert_eq!(comment_only("a.rs", "\n"), Some(vec![false]));
    assert_eq!(git_lines("a\r\n// b\r\n"), ["a", "// b"]);
    assert_eq!(comment_only("a.rs", "a\r\n// b\r\n"), Some(vec![N, C]));
    assert_eq!(line_count(b"a\nb\n"), 2);
    assert_eq!(line_count(b"a\nb"), 2);
    assert_eq!(line_count(b""), 0);
    assert_eq!(line_count(b"\xff\n\xfe"), 2);
}

#[test]
fn json_and_unknown_files_have_no_language() {
    assert_eq!(comment_only("package.json", "// a\n"), None);
    assert_eq!(comment_only("notes.txt", "# a\n"), None);
    assert_eq!(comment_only("bin/tool", "# a\n"), None);
    assert_eq!(
        comment_only("bin/tool", "#!/usr/bin/env node\n// a\n"),
        None
    );
}

// --- per language -------------------------------------------------------------------------

#[test]
fn rust() {
    assert_flags(
        "crates/core/src/lib.rs",
        &[
            (C, "// a comment"),
            (C, "    /// a doc comment"),
            (C, "//! an inner doc comment"),
            (N, "let a = 1; // trailing"),
            (N, ""),
            (N, "   "),
            (N, "fn main() {}"),
        ],
    );
}

#[test]
fn typescript() {
    assert_flags(
        "web/src/app.tsx",
        &[
            (C, "// a comment"),
            (N, "const a = 1; // trailing"),
            (N, ""),
            (C, "  /* inline block */"),
            (N, "const b = /* inside */ 2;"),
        ],
    );
}

#[test]
fn javascript() {
    for path in ["a.js", "a.mjs", "a.cjs", "a.jsx", "a.mts", "a.cts", "a.ts"] {
        assert_flags(
            path,
            &[
                (C, "// a comment"),
                (N, "let a = 'x'; // trailing"),
                (N, ""),
            ],
        );
    }
}

#[test]
fn python() {
    assert_flags(
        "tools/a.py",
        &[
            (C, "# a comment"),
            (C, "    # indented"),
            (N, "a = 1  # trailing"),
            (N, ""),
            (N, "b = '#' + \"#\""),
        ],
    );
}

#[test]
fn shell() {
    for path in ["scripts/a.sh", "scripts/a.bash"] {
        assert_flags(
            path,
            &[
                (C, "# a comment"),
                (N, "echo a # trailing"),
                (N, ""),
                (N, "echo a;# after a separator"),
                (C, "  # indented"),
            ],
        );
    }
}

#[test]
fn yaml() {
    for path in ["a.yaml", ".github/workflows/a.yml"] {
        assert_flags(
            path,
            &[
                (C, "# a comment"),
                (N, "key: value # trailing"),
                (N, ""),
                (C, "  # indented"),
            ],
        );
    }
}

#[test]
fn toml() {
    assert_flags(
        "Cargo.toml",
        &[
            (C, "# a comment"),
            (N, "a = 1 # trailing"),
            (N, ""),
            (N, "b = \"#\" # trailing"),
            (N, "c = '#'"),
        ],
    );
}

#[test]
fn sql() {
    assert_flags(
        "migrations/1.sql",
        &[
            (C, "-- a comment"),
            (N, "select 1; -- trailing"),
            (N, ""),
            (C, "/* a block */"),
            (N, "select \"--\" from t;"),
        ],
    );
}

#[test]
fn protobuf() {
    assert_flags(
        "proto/a.proto",
        &[
            (C, "// a comment"),
            (N, "string a = 1; // trailing"),
            (N, ""),
            (C, "/* a block */"),
            (N, "option a = \"//\";"),
        ],
    );
}

#[test]
fn markdown() {
    assert_flags(
        "docs/a.md",
        &[
            (C, "<!-- a comment -->"),
            (N, "Prose. <!-- trailing -->"),
            (N, ""),
            (N, "# A heading"),
            (N, "Prose with // and # markers."),
        ],
    );
}

#[test]
fn html_and_xml() {
    for path in ["a.html", "a.htm", "a.xml", "a.plist", "a.svg"] {
        assert_flags(
            path,
            &[
                (C, "  <!-- a comment -->"),
                (N, "<p>a</p> <!-- trailing -->"),
                (N, ""),
                (N, "<p>```<!-- c -->```</p>"),
            ],
        );
    }
}

#[test]
fn name_matched_configs() {
    for path in [
        "Dockerfile",
        "docker/Dockerfile.dev",
        "docker/runner.Dockerfile",
        "Makefile",
        "build/rules.mk",
        ".github/CODEOWNERS",
        "VENDOR",
        ".gitignore",
        ".gitattributes",
        ".dockerignore",
        ".prettierignore",
        ".shellcheckrc",
    ] {
        assert_flags(
            path,
            &[
                (C, "# a comment"),
                (N, "RUN echo a # trailing"),
                (N, ""),
                (C, "  # indented"),
                (N, "; not a comment here"),
            ],
        );
    }
    for path in [".editorconfig", "deploy/a.service", "a.socket", "a.timer"] {
        assert_flags(
            path,
            &[
                (C, "# a comment"),
                (C, "; a comment"),
                (N, "a = b # trailing"),
                (N, ""),
            ],
        );
    }
}

// --- block comments -------------------------------------------------------------------------

#[test]
fn a_multi_line_block_goes_by_whole_lines() {
    assert_flags(
        "a.rs",
        &[
            (C, "/*"),
            (C, " * inside"),
            (N, ""),
            (C, " */"),
            (N, "fn a() {}"),
        ],
    );
}

#[test]
fn a_rust_block_nests() {
    assert_flags(
        "a.rs",
        &[
            (C, "/* outer"),
            (C, "   /* inner */"),
            (C, "   still outer"),
            (C, "*/"),
            (N, "fn a() {}"),
        ],
    );
}

#[test]
fn rust_doc_blocks_are_comments() {
    assert_flags(
        "a.rs",
        &[
            (C, "/**"),
            (C, " * A doc block."),
            (C, " */"),
            (C, "/*! An inner doc block."),
            (C, " */"),
            (N, "fn a() {}"),
        ],
    );
}

#[test]
fn a_typescript_doc_block_is_a_comment() {
    assert_flags(
        "a.ts",
        &[
            (C, "/**"),
            (C, " * A doc block /* not nested"),
            (C, " */"),
            (N, "export const a = 1;"),
        ],
    );
}

#[test]
fn an_sql_block_nests() {
    assert_flags(
        "a.sql",
        &[
            (C, "/* outer"),
            (C, "   /* inner */"),
            (C, "   still outer */"),
            (N, "select 1;"),
        ],
    );
}

#[test]
fn a_multi_line_html_comment() {
    assert_flags(
        "a.md",
        &[
            (C, "<!--"),
            (C, "  inside"),
            (N, ""),
            (C, "  ``` not a fence"),
            (C, "-->"),
            (N, "Prose."),
        ],
    );
}

#[test]
fn code_before_an_opener_or_after_a_closer_counts() {
    assert_flags(
        "a.rs",
        &[
            (N, "let a = 1; /* opens"),
            (C, "   inside"),
            (N, "closes */ let b = 2;"),
            (C, "// after"),
        ],
    );
}

// --- traps: Rust ----------------------------------------------------------------------------

#[test]
fn rust_markers_in_strings_are_content() {
    assert_flags(
        "a.rs",
        &[
            (N, "let a = \"// not a comment /*\";"),
            (C, "// a comment"),
            (N, "let b = \"a string"),
            (N, "// still the string\";"),
            (C, "// a comment"),
            (N, "let c = r#\"a raw \"// string"),
            (N, "/* still raw \"#;"),
            (C, "// a comment"),
            (N, "let d = br\"/*\"; let e = b\"//\";"),
            (C, "// a comment"),
        ],
    );
}

#[test]
fn rust_raw_identifiers_and_lifetimes_open_nothing() {
    assert_flags(
        "a.rs",
        &[
            (N, "let r#type = 1;"),
            (C, "// a comment"),
            (N, "fn f<'a>(x: &'a str) -> &'a str { 'outer: loop {} }"),
            (C, "// a comment"),
            (N, "let c = '\"'; let d = '\\''; let e = '/';"),
            (C, "// a comment"),
        ],
    );
}

// --- traps: TypeScript and JavaScript -------------------------------------------------------

#[test]
fn template_literals_hold_expressions_and_markers() {
    assert_flags(
        "a.ts",
        &[
            (N, "const a = `x ${ \"a`b\" } // not a comment"),
            (N, "// still the template ${ `nested // ${1}` } /*"),
            (N, "end`;"),
            (C, "// a comment"),
            (N, "const b = `${ { k: 1 }.k } //`; // trailing"),
            (C, "/* a comment */"),
        ],
    );
}

// --- traps: Python --------------------------------------------------------------------------

#[test]
fn python_docstrings_are_strings() {
    assert_flags(
        "a.py",
        &[
            (N, "def f():"),
            (N, "    \"\"\"A docstring."),
            (N, ""),
            (N, "    # not a comment, inside the docstring"),
            (N, "    \"\"\""),
            (C, "    # a comment"),
            (N, "    x = r'''#'''"),
            (C, "# a comment"),
        ],
    );
}

// --- traps: shell ---------------------------------------------------------------------------

#[test]
fn a_heredoc_is_content() {
    assert_flags(
        "a.sh",
        &[
            (N, "cat <<EOF # opens"),
            (N, "# not a comment"),
            (N, "EOF"),
            (C, "# a comment"),
            (N, "cat <<-'END'"),
            (N, "\t# not a comment"),
            (N, "\tEND"),
            (C, "# a comment"),
            (N, "cat <<\"A\" <<B"),
            (N, "# in A"),
            (N, "A"),
            (N, "# in B"),
            (N, "B"),
            (C, "# a comment"),
        ],
    );
}

#[test]
fn herestrings_and_arithmetic_open_no_heredoc() {
    assert_flags(
        "a.sh",
        &[
            (N, "read a <<< \"$b\""),
            (C, "# a comment"),
            (N, "x=$(( x << 2 ))"),
            (C, "# a comment"),
            (N, "(( y <<= 1 ))"),
            (C, "# a comment"),
            (N, "echo \"<<EOF\""),
            (C, "# a comment"),
        ],
    );
}

#[test]
fn mid_word_hashes_are_content() {
    assert_flags(
        "a.sh",
        &[
            (N, "echo a#'b"),
            (N, "# the quote a mid-word hash leaves open'"),
            (C, "# a comment"),
            (N, "echo ${#x} $#"),
            (C, "# a comment"),
            (N, "echo 'a"),
            (N, "# inside the quote'"),
            (C, "# a comment"),
            (N, "echo $'it\\'s'"),
            (C, "# a comment"),
        ],
    );
}

// --- traps: YAML ----------------------------------------------------------------------------

#[test]
fn a_block_scalar_holds_hash_lines() {
    assert_flags(
        "a.yml",
        &[
            (N, "run: | # a trailing comment"),
            (N, "  # not a comment"),
            (N, ""),
            (N, "  echo a"),
            (C, "# a comment"),
            (N, "  - script: >-"),
            (N, "      # not a comment"),
            (C, "  # a comment"),
        ],
    );
}

#[test]
fn quotes_open_only_where_a_scalar_starts() {
    assert_flags(
        "a.yaml",
        &[
            (N, "key: it's"),
            (C, "# a comment"),
            (N, "key: a#b"),
            (C, "# a comment"),
            (N, "key: 'a # b"),
            (N, "  # still quoted'"),
            (C, "# a comment"),
            (N, "list: [a, \"# b\"]"),
            (C, "# a comment"),
        ],
    );
}

// --- traps: TOML ----------------------------------------------------------------------------

#[test]
fn a_toml_multi_line_string_is_content() {
    assert_flags(
        "a.toml",
        &[
            (N, "a = \"\"\""),
            (N, "# not a comment"),
            (N, "\"\"\""),
            (C, "# a comment"),
            (N, "b = '''"),
            (N, "# not a comment \\'''"),
            (C, "# a comment"),
        ],
    );
}

// --- traps: Dockerfile ----------------------------------------------------------------------

#[test]
fn a_dockerfile_quote_carries_no_state() {
    assert_flags("Dockerfile", &[(N, "RUN echo don't"), (C, "# a comment")]);
}

// --- traps: SQL -----------------------------------------------------------------------------

#[test]
fn sql_markers_in_strings_and_dollar_quotes_are_content() {
    assert_flags(
        "a.sql",
        &[
            (N, "select '-- not a comment', 'it''s';"),
            (C, "-- a comment"),
            (N, "create function f() returns int as $body$"),
            (N, "-- not a comment"),
            (N, "/* nor this */"),
            (N, "$body$ language sql;"),
            (C, "-- a comment"),
            (N, "select $1, $$ -- $$;"),
            (C, "-- a comment"),
        ],
    );
}

// --- traps: Markdown ------------------------------------------------------------------------

#[test]
fn markdown_code_holds_no_comment() {
    assert_flags(
        "a.md",
        &[
            (N, "```html"),
            (N, "<!-- not a comment -->"),
            (N, "```"),
            (C, "<!-- a comment -->"),
            (N, ""),
            (N, "    <!-- an indented code block -->"),
            (N, ""),
            (N, "    <!-- still the block -->"),
            (N, "Prose with `<!--` in a span."),
            (C, "<!-- a comment -->"),
            (N, "~~~"),
            (N, "<!--"),
            (N, "~~~"),
            (N, "# A heading"),
            (C, "<!-- a comment -->"),
        ],
    );
}

// --- traps: shebangs ------------------------------------------------------------------------

#[test]
fn a_shebang_line_counts() {
    for path in ["a.sh", "a.py", "a.yaml", "a.toml", "Makefile"] {
        assert_flags(path, &[(N, "#!/bin/sh"), (C, "# a comment")]);
    }
}

#[test]
fn extensionless_files_go_by_their_shebang() {
    for shebang in [
        "#!/usr/bin/env python3",
        "#!/usr/bin/env -S python3 -u",
        "#!/usr/bin/python3.12",
    ] {
        assert_flags(
            "bin/tool",
            &[
                (N, shebang),
                (N, "x = '''"),
                (N, "# in a string"),
                (N, "'''"),
                (C, "# a comment"),
            ],
        );
    }
    for shebang in ["#!/bin/sh", "#!/usr/bin/env bash", "#!/bin/zsh"] {
        assert_flags(
            "bin/tool",
            &[(N, shebang), (N, "echo a#b"), (C, "# a comment")],
        );
    }
}

#[test]
fn a_code_span_runs_across_lines_until_it_closes_or_the_paragraph_ends() {
    assert_flags(
        "a.md",
        &[
            (N, "Text `a"),
            (N, "<!-- b` more"),
            (N, "code line"),
            (C, "<!-- a comment -->"),
            (N, "A stray ` backtick"),
            (N, "<!-- in the open span"),
            (N, ""),
            (C, "<!-- a comment after the paragraph -->"),
            (N, "see `a"),
            (N, "```sh"),
            (N, "echo `"),
            (N, "<!-- x -->"),
            (N, "```"),
            (C, "<!-- a comment after the fence -->"),
        ],
    );
}

#[test]
fn a_fence_under_a_list_item_holds_no_comment() {
    assert_flags(
        "a.md",
        &[
            (N, "1. Step:"),
            (N, "    ```html"),
            (N, "    <!-- x -->"),
            (N, "    ```"),
            (C, "<!-- a comment -->"),
            (N, "- Item:"),
            (N, ""),
            (N, "  ```"),
            (N, "  <!-- y -->"),
            (N, "Less indented: the item and its fence end."),
            (C, "<!-- a comment -->"),
            (N, "Prose."),
            (N, "    ~~~ not a fence: a paragraph's continuation"),
            (C, "<!-- a comment -->"),
        ],
    );
}

#[test]
fn rust_raw_c_strings_are_content() {
    assert_flags(
        "a.rs",
        &[
            (N, "let a = cr#\"a\"b\"#;"),
            (C, "// a comment"),
            (N, "let b = c\"//\";"),
            (C, "// a comment"),
        ],
    );
}

#[test]
fn sql_escape_strings_take_backslashes() {
    assert_flags(
        "a.sql",
        &[
            (N, "select E'it\\'s';"),
            (C, "-- a comment"),
            (N, "select E'\\' -- not a comment';"),
            (C, "-- a comment"),
            (N, "select e'\\\\';"),
            (C, "-- a comment"),
            (N, "select 'a\\';"),
            (C, "-- a comment"),
            (N, "select fe'a\\';"),
            (C, "-- a comment"),
        ],
    );
}
