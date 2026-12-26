//! Token scrubbing: the spans of GitHub tokens, AWS access key ids and private keys, and the
//! scrubbed text. The fixtures are built from pieces at run time, so that no secret scanner
//! takes them for secrets.

use mintswarm_domain::scrub::{REDACTED, TokenKind, TokenSpan, scrub_tokens, token_spans};

fn dashes() -> String {
    "-".repeat(5)
}

/// A GitHub token with `prefix` and `len` characters after it.
fn github_token(prefix: &str, len: usize) -> String {
    let rest: String = "Ab3".chars().cycle().take(len).collect();
    format!("{prefix}{rest}")
}

fn ghp() -> String {
    format!("gh{}", "p_")
}

fn pat() -> String {
    format!("github{}", "_pat_")
}

fn aws_key_id() -> String {
    format!("AK{}{}", "IA", "Q7".repeat(8))
}

fn begin(label: &str) -> String {
    let d = dashes();
    format!("{d}BEGIN {label}{d}")
}

fn end(label: &str) -> String {
    let d = dashes();
    format!("{d}END {label}{d}")
}

fn private_label() -> String {
    ["RSA", "PRIVATE", "KEY"].join(" ")
}

fn span(range: std::ops::Range<usize>, kind: TokenKind) -> TokenSpan {
    TokenSpan { range, kind }
}

#[test]
fn each_kind_gives_its_span_and_is_redacted() {
    let token = github_token(&ghp(), 20);
    let text = format!("token {token} here");
    assert_eq!(
        token_spans(&text),
        [span(6..6 + token.len(), TokenKind::GithubToken)]
    );
    assert_eq!(scrub_tokens(&text).text, format!("token {REDACTED} here"));

    let token = format!("{}_and_more", github_token(&pat(), 22));
    let text = format!("({token})");
    assert_eq!(
        token_spans(&text),
        [span(1..1 + token.len(), TokenKind::GithubToken)]
    );

    let key = aws_key_id();
    let text = format!("key={key}.");
    assert_eq!(token_spans(&text), [span(4..24, TokenKind::AwsKeyId)]);
    assert_eq!(scrub_tokens(&text).text, format!("key={REDACTED}."));
    // Seventeen characters, or a letter after the sixteen, make no key id.
    assert_eq!(token_spans(&format!("{key}Q")), []);
    assert_eq!(token_spans(&format!("x{key}")), []);
}

#[test]
fn a_long_github_token_is_redacted_whole() {
    let token = github_token(&ghp(), 36);
    let scrubbed = scrub_tokens(&format!("{token}!"));
    assert_eq!(scrubbed.text, format!("{REDACTED}!"));
    assert_eq!(scrubbed.spans[0].range, 0..token.len());
    // Fewer than twenty characters, or a prefix inside a word, make no token.
    assert_eq!(token_spans(&github_token(&ghp(), 19)), []);
    assert_eq!(token_spans(&format!("x{}", github_token(&ghp(), 30))), []);
}

#[test]
fn a_private_key_is_redacted_from_begin_to_end() {
    let label = private_label();
    let block = format!("{}\nMIIB\nAAAA\n{}", begin(&label), end(&label));
    let text = format!("before\n{block}\nafter");
    assert_eq!(
        token_spans(&text),
        [span(7..7 + block.len(), TokenKind::PrivateKey)]
    );
    assert_eq!(
        scrub_tokens(&text).text,
        format!("before\n{REDACTED}\nafter")
    );

    // Without an END line, the rest of the text goes.
    let text = format!("before\n{}\nMIIB\nAAAA\n", begin(&label));
    assert_eq!(scrub_tokens(&text).text, format!("before\n{REDACTED}"));

    // A public key is no secret.
    let public = format!("{}\nMIIB\n{}", begin("PUBLIC KEY"), end("PUBLIC KEY"));
    assert_eq!(token_spans(&public), []);
}

#[test]
fn a_github_token_inside_a_private_key_gives_both_spans() {
    let label = private_label();
    let token = github_token(&ghp(), 24);
    let block = format!("{}\n{token}\n{}", begin(&label), end(&label));
    let spans = token_spans(&block);
    let token_start = begin(&label).len() + 1;
    assert_eq!(
        spans,
        [
            span(0..block.len(), TokenKind::PrivateKey),
            span(
                token_start..token_start + token.len(),
                TokenKind::GithubToken
            ),
        ]
    );
    let scrubbed = scrub_tokens(&format!("{block} tail"));
    assert_eq!(scrubbed.text, format!("{REDACTED} tail"));
    assert_eq!(scrubbed.spans.len(), 2);
}

#[test]
fn a_text_with_no_secret_is_unchanged() {
    for text in [
        "",
        "plain text",
        "ghp_ is a prefix",
        "AKIA alone",
        "café — naïve",
    ] {
        let scrubbed = scrub_tokens(text);
        assert_eq!(scrubbed.text, text);
        assert_eq!(scrubbed.spans, []);
    }
}
