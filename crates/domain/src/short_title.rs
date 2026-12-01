//! Short work-item names (#528): the characters a display shows and how long a name may be.
//!
//! A display shows an item's `msw-short-title` value sanitised, or, when that leaves nothing,
//! its title cut ([`cut_title`]). Only the cut title ever leaves the tracker adapter, so a
//! display never holds a full title. [`is_name`] checks a short title before it is written.

/// The widest name a display shows, in characters.
pub const WIDTH: usize = 24;

/// `value` with every character other than ASCII letters, digits, space and `- . / &`
/// replaced by a space, runs of spaces collapsed, then trimmed, cut to [`WIDTH`] and trimmed
/// again.
pub fn sanitise(value: &str) -> String {
    let mut out = String::with_capacity(value.len().min(WIDTH * 4));
    for c in value.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '/' | '&') {
            c
        } else {
            ' '
        };
        if c == ' ' && (out.is_empty() || out.ends_with(' ')) {
            continue;
        }
        out.push(c);
    }
    // Every character kept is ASCII, so byte and character positions agree.
    out.truncate(WIDTH.min(out.len()));
    out.trim_end().to_owned()
}

/// Whether `value` has a short title's shape, as the analyse stage proposes one: two or three
/// words of ASCII letters and digits, separated by single spaces, at most [`WIDTH`] characters.
pub fn is_name(value: &str) -> bool {
    let words = value.split(' ');
    value.len() <= WIDTH
        && matches!(words.clone().count(), 2 | 3)
        && words
            .into_iter()
            .all(|word| !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// `title` without a Conventional Commits prefix (`type(scope)!: `), sanitised.
pub fn cut_title(title: &str) -> String {
    sanitise(strip_prefix(title))
}

/// `title` after a leading `type`, an optional `(scope)` and `!`, a `:` and spaces; `title`
/// itself when it does not start that way.
fn strip_prefix(title: &str) -> &str {
    let kind = title.bytes().take_while(u8::is_ascii_lowercase).count();
    if kind == 0 {
        return title;
    }
    let mut rest = &title[kind..];
    if let Some(scoped) = rest.strip_prefix('(') {
        match scoped.find(')') {
            Some(end) => rest = &scoped[end + 1..],
            None => return title,
        }
    }
    rest = rest.strip_prefix('!').unwrap_or(rest);
    match rest.strip_prefix(':') {
        Some(after) => after.trim_start(),
        None => title,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_two_or_three_single_spaced_ascii_words() {
        for good in [
            "Board service",
            "Tool field writer",
            "abcdefghijk mnopqrstuvwx",
            "v2 runner",
        ] {
            assert!(is_name(good), "{good:?}");
        }
        assert_eq!("abcdefghijk mnopqrstuvwx".len(), WIDTH);
        for bad in [
            "Board",
            "One two three four",
            "Board  service",
            " Board service",
            "Board service ",
            "Board-service x",
            "Board service!",
            "Börd service",
            "Board\tservice",
            "abcdefghijkl mnopqrstuvwx",
            "",
        ] {
            assert!(!is_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn sanitise_keeps_the_display_set_and_collapses_spaces() {
        assert_eq!(sanitise("Board service"), "Board service");
        assert_eq!(sanitise("  Board\tservice  "), "Board service");
        assert_eq!(sanitise("Börd: service!"), "B rd service");
        assert_eq!(sanitise("CI/CD & docs-v1.2"), "CI/CD & docs-v1.2");
        assert_eq!(sanitise("¿¡"), "");
        assert_eq!(sanitise(""), "");
    }

    #[test]
    fn sanitise_cuts_at_the_width_and_trims_the_cut() {
        assert_eq!(
            sanitise("Read-only board service for the yasf.fly board"),
            "Read-only board service"
        );
        assert_eq!(
            sanitise("abcdefghijklmnopqrstuvwxyz"),
            "abcdefghijklmnopqrstuvwx"
        );
        assert_eq!(sanitise(&"a".repeat(WIDTH)).len(), WIDTH);
    }

    #[test]
    fn cut_title_drops_a_conventional_prefix() {
        assert_eq!(
            cut_title("feat(core): blob store in the plane"),
            "blob store in the plane"
        );
        assert_eq!(cut_title("fix(core,agents)!: retry limit"), "retry limit");
        assert_eq!(cut_title("docs: glossary entry"), "glossary entry");
        assert_eq!(cut_title("feat(): empty scope"), "empty scope");
        assert_eq!(cut_title("Short work-item names"), "Short work-item names");
        assert_eq!(cut_title("feat(core blob store"), "feat core blob store");
        assert_eq!(cut_title("note: "), "");
    }
}
