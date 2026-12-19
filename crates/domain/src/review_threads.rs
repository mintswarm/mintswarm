//! The rule that reads the bee's review threads, shared by the keeper's landing, its `tool
//! settle-threads` before approval is asked, and the runner's address round.
//!
//! Only threads whose first comment is by the bee count. GitHub's GraphQL names an App without
//! its `[bot]` suffix, so the author is compared with the bee's login with or without it,
//! ignoring ASCII case ([`is_bee`]). A thread's finding is the first `**F1 ·` in its first
//! comment, an upper-case ASCII letter and digits after `**`, then ` ·` ([`finding_of`]), and
//! its round the first `(round N)` ([`round_of`]). A round artefact's title is the first line
//! after its frontmatter block, `PREFIX N:` ([`titled_round`]).

use std::collections::BTreeSet;

use crate::tracker::{Login, ReviewThread};

/// Whether `author` is the bee, `bee` with or without its `[bot]` suffix, ignoring ASCII case.
pub fn is_bee(author: &Login, bee: &Login) -> bool {
    let bare = |login: &str| {
        let len = login.len();
        if len >= 5
            && login.is_char_boundary(len - 5)
            && login[len - 5..].eq_ignore_ascii_case("[bot]")
        {
            login[..len - 5].to_owned()
        } else {
            login.to_owned()
        }
    };
    bare(&author.0).eq_ignore_ascii_case(&bare(&bee.0))
}

/// Whether anyone but `apps`, our own Apps, commented in `thread` after its first comment, each
/// App matched as [`is_bee`] matches the bee. A later comment whose author the read does not
/// name counts as someone else's.
pub fn objected(thread: &ReviewThread, apps: &[&Login]) -> bool {
    thread.later_authors.iter().any(|author| {
        !author
            .as_ref()
            .is_some_and(|author| apps.iter().any(|app| is_bee(author, app)))
    })
}

/// The first finding id in `body`: `**`, an upper-case ASCII letter, digits, then ` ·`.
pub fn finding_of(body: &str) -> Option<String> {
    body.match_indices("**").find_map(|(at, _)| {
        let rest = &body[at + 2..];
        let mut chars = rest.char_indices();
        let (_, letter) = chars.next()?;
        if !letter.is_ascii_uppercase() {
            return None;
        }
        let digits = rest[1..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let end = 1 + digits;
        rest[end..]
            .starts_with(" ·")
            .then(|| rest[..end].to_owned())
    })
}

/// The first round in `body`: `(round N)`.
pub fn round_of(body: &str) -> Option<u64> {
    body.match_indices("(round ").find_map(|(at, marker)| {
        let rest = &body[at + marker.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || !rest[digits..].starts_with(')') {
            return None;
        }
        rest[..digits].parse().ok()
    })
}

/// The round in `body`'s title, its first line (the text after a frontmatter block), when it
/// is `PREFIX N:` with N a positive number without a leading zero.
pub fn titled_round(body: &str, prefix: &str) -> Option<u64> {
    let title = body.lines().next()?;
    let rest = title.strip_prefix(prefix)?;
    let (number, _) = rest.split_once(':')?;
    if number.is_empty() || number.starts_with('0') || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

/// The open bee threads of `round` whose finding is among `fixed`, in thread order: a thread
/// counts when it is unresolved, its first comment is by `bee`, and that comment names `round`
/// and one of `fixed`. A thread with no readable round or finding never counts.
pub fn fixed_threads<'a>(
    threads: &'a [ReviewThread],
    round: u64,
    fixed: &BTreeSet<String>,
    bee: &Login,
) -> Vec<&'a ReviewThread> {
    threads
        .iter()
        .filter(|thread| !thread.resolved)
        .filter(|thread| {
            thread
                .first_author
                .as_ref()
                .is_some_and(|author| is_bee(author, bee))
        })
        .filter(|thread| {
            let body = thread.first_body.as_deref().unwrap_or_default();
            round_of(body) == Some(round)
                && finding_of(body).is_some_and(|finding| fixed.contains(&finding))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use crate::tracker::{Login, ReviewThread};

    use super::{finding_of, fixed_threads, is_bee, objected, round_of, titled_round};

    #[test]
    fn the_finding_and_round_are_the_first_of_their_form() {
        assert_eq!(
            finding_of("**F12 · major** (round 3) text").as_deref(),
            Some("F12")
        );
        assert_eq!(finding_of("**f1 · major**"), None);
        assert_eq!(finding_of("**F · major**"), None);
        assert_eq!(finding_of("**F1· major**"), None);
        assert_eq!(
            finding_of("x **Q** then **B7 · nit**").as_deref(),
            Some("B7")
        );
        assert_eq!(round_of("**F1 · major** (round 3)"), Some(3));
        assert_eq!(round_of("(round x) (round 12)"), Some(12));
        assert_eq!(round_of("(round )"), None);
    }

    #[test]
    fn a_later_comment_by_anyone_but_our_apps_is_an_objection() {
        let (bee, keeper) = (Login("bee[bot]".into()), Login("keeper[bot]".into()));
        let later = |authors: &[Option<&str>]| {
            let mut thread = thread("T1", false, "bee", None);
            thread.later_authors = authors
                .iter()
                .map(|author| author.map(|author| Login(author.into())))
                .collect();
            objected(&thread, &[&bee, &keeper])
        };
        assert!(!later(&[]));
        assert!(!later(&[Some("bee"), Some("keeper"), Some("Keeper[bot]")]));
        assert!(later(&[Some("someone")]));
        assert!(later(&[Some("someone"), Some("bee")]));
        assert!(later(&[Some("another[bot]")]));
        assert!(later(&[None]));
    }

    #[test]
    fn the_bee_is_matched_with_or_without_its_bot_suffix() {
        let bee = Login("mintswarm-dev-bee[bot]".into());
        assert!(is_bee(&Login("mintswarm-dev-bee".into()), &bee));
        assert!(is_bee(&Login("Mintswarm-Dev-Bee[BOT]".into()), &bee));
        assert!(!is_bee(&Login("mintswarm-dev-keeper".into()), &bee));
    }

    #[test]
    fn a_title_names_its_round() {
        assert_eq!(
            titled_round("# Address round 2: x\n", "# Address round "),
            Some(2)
        );
        assert_eq!(
            titled_round("\n# Address round 2: x", "# Address round "),
            None
        );
        assert_eq!(
            titled_round("# Address round 02: x", "# Address round "),
            None
        );
        assert_eq!(
            titled_round("# Review round 4: y", "# Address round "),
            None
        );
    }

    fn thread(id: &str, resolved: bool, author: &str, body: Option<&str>) -> ReviewThread {
        ReviewThread {
            id: id.into(),
            resolved,
            first_author: Some(Login(author.into())),
            first_body: body.map(str::to_owned),
            later_authors: Vec::new(),
        }
    }

    #[test]
    fn only_open_bee_threads_of_the_round_with_a_fixed_finding_are_selected() {
        let bee = Login("mintswarm-dev-bee[bot]".into());
        let threads = [
            thread(
                "T1",
                false,
                "mintswarm-dev-bee",
                Some("**F1 · major** (round 1)"),
            ),
            thread(
                "T2",
                false,
                "mintswarm-dev-bee",
                Some("**F2 · minor** (round 1)"),
            ),
            thread(
                "T3",
                false,
                "mintswarm-dev-bee",
                Some("**F1 · major** (round 2)"),
            ),
            thread("T4", false, "someone", Some("**F1 · major** (round 1)")),
            thread(
                "T5",
                true,
                "mintswarm-dev-bee",
                Some("**F1 · major** (round 1)"),
            ),
            thread(
                "T6",
                false,
                "mintswarm-dev-bee",
                Some("**F1 · major** no round"),
            ),
            thread("T7", false, "mintswarm-dev-bee", None),
            thread(
                "T8",
                false,
                "mintswarm-dev-bee[bot]",
                Some("**F3 · nit** (round 1)"),
            ),
        ];
        let fixed: BTreeSet<String> = ["F1".to_owned(), "F3".to_owned()].into();
        let ids: Vec<&str> = fixed_threads(&threads, 1, &fixed, &bee)
            .iter()
            .map(|thread| thread.id.as_str())
            .collect();
        assert_eq!(ids, ["T1", "T8"]);
    }
}
