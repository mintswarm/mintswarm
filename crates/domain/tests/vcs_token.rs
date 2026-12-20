//! A `vcs::Token` never shows its secret in debug output.

use mintswarm_domain::vcs::Token;

const SECRET: &str = "ghs_s3cr3t-t0k3n-value";

#[test]
fn debug_redacts_the_secret() {
    let token = Token::new(SECRET);
    for text in [format!("{token:?}"), format!("{token:#?}")] {
        assert!(text.contains("<redacted>"), "{text}");
        assert!(!text.contains(SECRET), "{text}");
    }
}

#[test]
fn expose_returns_the_secret() {
    assert_eq!(Token::new(SECRET).expose(), SECRET);
}
