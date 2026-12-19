//! Matchers of any capability: their language, cover and the file names of rules. The digests
//! were computed outside the crate, with `shasum -a 256`.

#![cfg(test)]

use mintswarm_domain::permissions::{BadMatcher, Capability, Matcher};

fn shell(text: &str, exact: bool) -> Matcher {
    Matcher::parse(Capability::Shell, text, exact).expect("a shell matcher")
}

fn path(text: &str) -> Matcher {
    Matcher::parse(Capability::Edit, text, false).expect("a path glob")
}

#[test]
fn each_capability_has_its_language() {
    for &capability in Capability::ALL {
        let glob = Matcher::parse(capability, "src/**", false);
        if capability == Capability::Shell {
            assert_eq!(glob, Err(BadMatcher::Glob));
            assert!(shell("git push", true).is_exact());
            assert!(!shell("git push", false).is_exact());
        } else {
            let glob = glob.expect("a path glob");
            assert_eq!(glob.to_string(), "src/**");
            assert!(!glob.is_exact());
            assert_eq!(
                Matcher::parse(capability, "src/**", true),
                Err(BadMatcher::ExactPath)
            );
        }
    }
}

#[test]
fn only_matchers_of_one_language_cover_each_other() {
    assert!(shell("git", false).covers(&shell("git push", true)));
    assert!(path("src/**").covers(&path("src/a/*.rs")));
    assert!(!path("src/a/*.rs").covers(&path("src/**")));
    assert!(!path("src").covers(&shell("src", false)));
    assert!(!shell("src", false).covers(&path("src")));
}

#[test]
fn a_file_name_holds_the_slug_and_the_digest() {
    for (matcher, name) in [
        (shell("git push", false), "git-push--c32f2b1a66f8.yaml"),
        (shell("git  'push'", true), "git-push--=c32f2b1a66f8.yaml"),
        (shell("echo 'A  B'", false), "echo-a-b--c4ce1d943f2f.yaml"),
        (path("**/**"), "--983987033f0e.yaml"),
        (path("src/**/*.rs"), "src-rs--176583b2913d.yaml"),
    ] {
        assert_eq!(matcher.file_name(), name);
    }
}

#[test]
fn a_slug_is_cut_to_48_characters() {
    let long = shell(
        "cargo test --package mintswarm-domain --test permissions_lexer",
        false,
    );
    assert_eq!(
        long.file_name(),
        "cargo-test-package-mintswarm-domain-test-permiss--e081c38ff6aa.yaml"
    );
    // Trimmed before it is cut, so a slug may end in the `-` it is cut at.
    let cut = shell("abcdefghijklmnopqrstuvwxyz abcdefghijklmnopqrst uvw", false);
    assert_eq!(
        cut.file_name(),
        "abcdefghijklmnopqrstuvwxyz-abcdefghijklmnopqrst---2022cf6b2f01.yaml"
    );
}
