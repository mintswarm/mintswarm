//! Glossary mode: the conditions a glossary PR lands on in place of an approval steer, since its
//! approval is upstream, in the source comment it cites.
//!
//! A glossary PR is opened by the bee from a [`GLOSSARY_BRANCH_PREFIX`] branch, which only the
//! bee may write. It lands when
//!
//! - the bee opened it, and it changes at least one file, every one of them (and a rename's
//!   previous path) [`GLOSSARY_FILE`] or under [`GLOSSARY_DIR`];
//! - its body's first line, trimmed, is [`GLOSSARY_MARKER`], and exactly one line is
//!   `Source: https://github.com/OWNER/NAME/(issues|pull)/N#issuecomment-ID` naming the
//!   repository, ignoring ASCII case, and only the `pull` form when the repository is a source
//!   tracker's locator, whose issues are never an approval: there the comment read must also be
//!   on that pull request, its own URL the one cited;
//! - that comment exists, was created before the PR, and is either a plan or design approval
//!   record by the keeper, with the digest line of its kind, or a comment by a person whose
//!   permission on the repository is admin or maintain. No permission is read for a keeper
//!   record, and a comment by any other bot, the bee included, is refused;
//! - no steer is on the PR (see [`steers::check_no_steer`](super::steers)).
//!
//! These are pure: the land operation reads the files, the source comment and the author's
//! permission, and passes them in.

use mintswarm_domain::tracker::{ChangedFile, Comment, Login, PullDetail, RepoRole};
use mintswarm_github::STEER_MARKER;

use super::steers::{body_lines, same_login};
use super::{Reason, Reasons};

/// The check run the glossary workflow makes on a glossary PR's head.
pub const GLOSSARY_CHECK: &str = "glossary";
/// The prefix of every glossary PR's branch.
pub const GLOSSARY_BRANCH_PREFIX: &str = "mintswarm-glossary/";
/// The first line of a glossary PR's body.
pub const GLOSSARY_MARKER: &str = "<!-- mintswarm: glossary -->";
/// The glossary file.
pub const GLOSSARY_FILE: &str = ".mintswarm/glossary.yaml";
/// The glossary's directory of term files.
pub const GLOSSARY_DIR: &str = ".mintswarm/glossary/";

/// The first lines of the approval records a glossary PR may cite, with their kind's name.
const SOURCE_RECORDS: [(&str, &str); 2] = [
    ("<!-- mintswarm: plan approved -->", "Plan"),
    ("<!-- mintswarm: design approved -->", "Design"),
];

/// What a glossary PR's source comment is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// A plan or design approval record by the keeper, with its digest line.
    KeeperRecord,
    /// Another comment by the keeper.
    KeeperOther,
    /// A comment by another bot.
    OtherBot,
    /// A comment by a person, whose permission must be read.
    Person(Login),
}

/// Whether `path` is the glossary file or a file under its directory.
pub fn is_glossary_path(path: &str) -> bool {
    path == GLOSSARY_FILE || (path.starts_with(GLOSSARY_DIR) && path.len() > GLOSSARY_DIR.len())
}

/// Checks the opener, the changed files and the body's marker of glossary PR `pull`.
pub(crate) fn check_opening(
    pull: &PullDetail,
    bee: &Login,
    files: &[ChangedFile],
    reasons: &mut Reasons,
) {
    if !pull
        .author
        .as_ref()
        .is_some_and(|author| same_login(author, bee))
    {
        reasons.refuse(
            Reason::NotOpenedByBee,
            format!(
                "the PR was opened by '{}', not {}",
                pull.author.as_ref().map_or("", |author| author.0.as_str()),
                bee.0
            ),
        );
    }
    if files.is_empty() {
        reasons.refuse(Reason::NoChangedFiles, "the PR changes no file");
    }
    for path in files.iter().flat_map(ChangedFile::paths) {
        if !is_glossary_path(path) {
            reasons.refuse(
                Reason::NonGlossaryFile,
                format!("the PR changes '{path}', which is not a glossary file"),
            );
        }
    }
    if pull.body.lines().next().map(str::trim) != Some(GLOSSARY_MARKER) {
        reasons.refuse(
            Reason::NoGlossaryMarker,
            format!("the PR body does not open with {GLOSSARY_MARKER}"),
        );
    }
}

/// The source comment a glossary PR cites: the number of the item it names and the comment's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cited {
    /// The number of the issue or pull request the line names.
    pub number: u64,
    /// The comment's id.
    pub id: u64,
}

/// The comment the line cites when it is
/// `Source: https://github.com/OWNER/NAME/(issues|pull)/N#issuecomment-ID` with `OWNER/NAME`
/// equal to `repo` ignoring ASCII case, and trailing whitespace only; the `issues` form only
/// when `issues` is true.
fn source_of(line: &str, repo: &str, issues: bool) -> Option<Cited> {
    let rest = line.strip_prefix("Source: https://github.com/")?;
    let cited = rest.get(..repo.len())?;
    if !cited.eq_ignore_ascii_case(repo) {
        return None;
    }
    let rest = rest.get(repo.len()..)?;
    let rest = rest
        .strip_prefix("/issues/")
        .filter(|_| issues)
        .or_else(|| rest.strip_prefix("/pull/"))?;
    let (number, rest) = rest.split_once('#')?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id = rest.strip_prefix("issuecomment-")?.trim_end();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(Cited {
        number: number.parse().ok()?,
        id: id.parse().ok()?,
    })
}

/// The one source comment glossary PR `pull` cites, or `None`, recording
/// [`Reason::SourceNotSingle`], when it cites none or more than one of `repo`. Without
/// `issue_sources`, for a `repo` that is a source tracker's locator, a comment on an issue is
/// not cited, and a body that cites one is refused saying so.
pub(crate) fn source_id(
    pull: &PullDetail,
    repo: &str,
    issue_sources: bool,
    reasons: &mut Reasons,
) -> Option<Cited> {
    let lines = || pull.body.lines();
    let sources: Vec<Cited> = lines()
        .filter_map(|line| source_of(line, repo, issue_sources))
        .collect();
    if let [one] = sources.as_slice() {
        return Some(*one);
    }
    let cites_issue = !issue_sources && lines().any(|line| source_of(line, repo, true).is_some());
    reasons.refuse(
        Reason::SourceNotSingle,
        if cites_issue {
            "the PR body cites an issue's comment of this repository, which is a source \
             tracker's: no issue of a source tracker is an approval"
        } else {
            "the PR body does not cite exactly one Source: comment of this repository"
        },
    );
    None
}

/// Refuses, with [`Reason::SourceNotSingle`], the source `comment` read for `cited` unless its
/// own URL is `https://github.com/{repo}/pull/{number}#issuecomment-{id}`, ignoring ASCII case:
/// on a source tracker's locator a source must be on the pull request cited, never on an issue,
/// however the PR body writes it. Gives whether it held.
pub(crate) fn check_on_pull(
    repo: &str,
    cited: Cited,
    comment: &Comment,
    reasons: &mut Reasons,
) -> bool {
    let expected = format!(
        "https://github.com/{repo}/pull/{}#issuecomment-{}",
        cited.number, cited.id
    );
    if comment.url.eq_ignore_ascii_case(&expected) {
        return true;
    }
    reasons.refuse(
        Reason::SourceNotSingle,
        format!(
            "the source comment {} is at {}, not on pull request #{} of this repository, which \
             is a source tracker's: no issue of a source tracker is an approval",
            cited.id, comment.url, cited.number
        ),
    );
    false
}

/// Whether `comment` is a plan or design approval record by the keeper: its first line names
/// the kind, its second is the steer marker, and a line of it, trimmed, is the digest line of
/// that kind, `- Plan sha256: HEX` or `- Design sha256: HEX` with 64 lowercase hex digits.
pub fn is_keeper_record(comment: &Comment, keeper: &Login) -> bool {
    let lines = body_lines(&comment.body);
    if !same_login(&comment.author, keeper) || lines.len() < 2 || lines[1] != STEER_MARKER {
        return false;
    }
    let Some((_, kind)) = SOURCE_RECORDS.iter().find(|(first, _)| *first == lines[0]) else {
        return false;
    };
    let prefix = format!("- {kind} sha256: ");
    lines.iter().any(|line| {
        line.trim().strip_prefix(&prefix).is_some_and(|hex| {
            hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    })
}

/// What `comment` is as a glossary PR's source.
pub fn source_kind(comment: &Comment, keeper: &Login) -> SourceKind {
    if is_keeper_record(comment, keeper) {
        SourceKind::KeeperRecord
    } else if same_login(&comment.author, keeper) {
        SourceKind::KeeperOther
    } else if comment.author_is_bot {
        SourceKind::OtherBot
    } else {
        SourceKind::Person(comment.author.clone())
    }
}

/// The role as GitHub's permission read names it.
fn role_name(role: RepoRole) -> &'static str {
    match role {
        RepoRole::Admin => "admin",
        RepoRole::Maintain => "maintain",
        RepoRole::Write => "write",
        RepoRole::Triage => "triage",
        RepoRole::Read => "read",
        RepoRole::NoAccess => "none",
    }
}

/// Checks the source comment `id` of glossary PR `pull`: who wrote it, by `kind`, with `role`
/// the permission read of a person's source (`None` when no read was made, `Some(None)` when it
/// failed), and that it was created before the PR.
pub(crate) fn check_source(
    id: u64,
    comment: &Comment,
    kind: &SourceKind,
    role: Option<Option<RepoRole>>,
    pull: &PullDetail,
    keeper: &Login,
    reasons: &mut Reasons,
) {
    match kind {
        SourceKind::KeeperRecord => {}
        SourceKind::KeeperOther => reasons.refuse(
            Reason::SourceNotRecord,
            format!(
                "the source comment {id} by {} is not a plan or design approval record with its \
                 digest line",
                keeper.0
            ),
        ),
        SourceKind::OtherBot => reasons.refuse(
            Reason::SourceByBot,
            format!("the source comment {id} was written by a bot that is not the keeper"),
        ),
        SourceKind::Person(login) => match role.flatten() {
            Some(RepoRole::Admin | RepoRole::Maintain) => {}
            Some(role) => reasons.refuse(
                Reason::SourceNotPermitted,
                format!(
                    "the source comment {id} is by '{}', whose permission on the repository is \
                     {}, not admin or maintain",
                    login.0,
                    role_name(role)
                ),
            ),
            None => reasons.refuse(
                Reason::SourceNotPermitted,
                format!(
                    "the permission of '{}', who wrote the source comment {id}, cannot be read",
                    login.0
                ),
            ),
        },
    }
    if comment.created_at >= pull.created_at {
        reasons.refuse(
            Reason::SourceNotBefore,
            format!("the source comment {id} was not written before the PR"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Cited, is_glossary_path, source_of};

    #[test]
    fn a_source_line_names_a_comment_of_the_repository_only() {
        let repo = "acme/widgets";
        let cited = "Source: https://github.com/Acme/Widgets/issues/12#issuecomment-345  ";
        let at = |number, id| Some(Cited { number, id });
        assert_eq!(source_of(cited, repo, true), at(12, 345));
        let on_pull = "Source: https://github.com/acme/widgets/pull/9#issuecomment-7";
        assert_eq!(source_of(on_pull, repo, true), at(9, 7));
        // Without issue sources, only the pull request form is cited.
        assert_eq!(source_of(cited, repo, false), None);
        assert_eq!(source_of(on_pull, repo, false), at(9, 7));
        for line in [
            "Source: https://github.com/acme/gadgets/issues/12#issuecomment-345",
            "Source: https://github.com/acme/widgets/issues/12#issuecomment-",
            "Source: https://github.com/acme/widgets/issues/x#issuecomment-1",
            "Source: https://github.com/acme/widgets/discussions/12#issuecomment-1",
            " Source: https://github.com/acme/widgets/issues/12#issuecomment-1",
            "Source: https://github.com/acme/widgets/issues/12#issuecomment-1x",
        ] {
            assert_eq!(source_of(line, repo, true), None, "{line}");
        }
    }

    #[test]
    fn only_the_glossary_file_and_files_under_its_directory_are_glossary_paths() {
        assert!(is_glossary_path(".mintswarm/glossary.yaml"));
        assert!(is_glossary_path(".mintswarm/glossary/keeper.yaml"));
        assert!(!is_glossary_path(".mintswarm/glossary/"));
        assert!(!is_glossary_path(".mintswarm/config.yaml"));
        assert!(!is_glossary_path("docs/glossary.yaml"));
    }
}
