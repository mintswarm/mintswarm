//! The message of a squash merge: the pull request's commit list with its `Co-authored-by`
//! trailers, rebuilt in the form the code host writes by default ([`commit_list`]).

use crate::cla::PrCommit;

/// The trailer key that names a co-author, matched ignoring ASCII case.
const CO_AUTHOR: &str = "Co-authored-by:";

/// The line that separates a list of several commits from its trailers.
const SEPARATOR: &str = "---------";

/// The squash message of `commits`, in their order.
///
/// Every line of a commit message that starts with `Co-authored-by:`, ignoring ASCII case, is a
/// trailer and is taken out of the commit's text. Each commit gives its git author as a trailer,
/// when it has both a name and an e-mail, then the trailers taken from its message. A trailer
/// already given, compared ignoring ASCII case, is left out.
///
/// With one commit the body is the commit's text without its first line; with several, each
/// commit's text prefixed `* `, separated by blank lines. The trailers follow the body one a
/// line, after a blank line, or after a `---------` line between blank lines when there are
/// several commits. An empty body leaves only the trailers, and no commits an empty message.
pub fn commit_list(commits: &[PrCommit]) -> String {
    let mut trailers: Vec<String> = Vec::new();
    let mut texts = Vec::with_capacity(commits.len());
    for commit in commits {
        let mut own = Vec::new();
        if let (Some(name), Some(email)) = (&commit.author.name, &commit.author.email) {
            own.push(format!("{CO_AUTHOR} {name} <{email}>"));
        }
        let mut kept = Vec::new();
        for line in commit.message.lines() {
            if is_trailer(line) {
                own.push(line.trim().to_owned());
            } else {
                kept.push(line);
            }
        }
        for trailer in own {
            if !trailers
                .iter()
                .any(|seen| seen.eq_ignore_ascii_case(&trailer))
            {
                trailers.push(trailer);
            }
        }
        texts.push(kept.join("\n").trim().to_owned());
    }
    let body = match texts.as_slice() {
        [] => String::new(),
        [one] => one
            .split_once('\n')
            .map_or("", |(_, rest)| rest)
            .trim()
            .to_owned(),
        several => several
            .iter()
            .map(|text| format!("* {text}"))
            .collect::<Vec<_>>()
            .join("\n\n"),
    };
    let trailers = trailers.join("\n");
    match (body.is_empty(), trailers.is_empty()) {
        (_, true) => body,
        (true, false) => trailers,
        (false, false) if commits.len() > 1 => format!("{body}\n\n{SEPARATOR}\n\n{trailers}"),
        (false, false) => format!("{body}\n\n{trailers}"),
    }
}

/// Whether `line` is a `Co-authored-by` trailer.
fn is_trailer(line: &str) -> bool {
    line.get(..CO_AUTHOR.len())
        .is_some_and(|key| key.eq_ignore_ascii_case(CO_AUTHOR))
}
