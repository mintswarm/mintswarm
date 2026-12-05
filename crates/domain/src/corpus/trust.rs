//! Whether an author is trusted on a tracker, design #848 §5.2.
//!
//! The rule depends on the tracker's case, and [`Evidence`] holds only what each case reads, so
//! a wrong combination cannot be built:
//!
//! | Case | Trusted when |
//! | --- | --- |
//! | tracking tracker | listed in `trusted.authors`, or the repository permission can write |
//! | source tracker with an installation | the repository permission can write |
//! | source tracker without one | `author_association` is OWNER, MEMBER or COLLABORATOR |

use crate::tracker::{Login, RepoRole};

/// GitHub's `author_association` of an item or comment, as far as trust reads it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AuthorAssociation {
    /// `OWNER`: the repository's owner.
    Owner,
    /// `MEMBER`: a member of the owning organisation.
    Member,
    /// `COLLABORATOR`: a collaborator on the repository.
    Collaborator,
    /// Any other value, as given.
    Other(String),
}

impl AuthorAssociation {
    /// The association GitHub names `value`, read exactly: only the upper-case `OWNER`, `MEMBER`
    /// and `COLLABORATOR` are their own variants, and anything else is [`Self::Other`].
    pub fn parse(value: &str) -> Self {
        match value {
            "OWNER" => Self::Owner,
            "MEMBER" => Self::Member,
            "COLLABORATOR" => Self::Collaborator,
            other => Self::Other(other.to_owned()),
        }
    }

    /// Whether the association counts as write access or higher.
    pub fn is_trusted(&self) -> bool {
        !matches!(self, Self::Other(_))
    }
}

/// What trust is judged from, by the tracker's case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence<'a> {
    /// A tracking tracker.
    Tracking {
        /// The author.
        login: &'a Login,
        /// The tracker's `trusted.authors`.
        trusted_authors: &'a [Login],
        /// The author's permission on the repository; `None` when it has none.
        permission: Option<RepoRole>,
    },
    /// A source tracker with an installation.
    Source {
        /// The author's permission on the repository; `None` when it has none.
        permission: Option<RepoRole>,
    },
    /// A source tracker without an installation.
    SourceWithoutInstallation {
        /// The `author_association` GitHub gives the item or comment.
        association: &'a AuthorAssociation,
    },
}

/// Whether the author `evidence` describes is trusted. Logins compare in ASCII lower case.
pub fn is_trusted(evidence: &Evidence<'_>) -> bool {
    let writes = |permission: Option<RepoRole>| permission.is_some_and(RepoRole::can_write);
    match evidence {
        Evidence::Tracking {
            login,
            trusted_authors,
            permission,
        } => {
            trusted_authors
                .iter()
                .any(|listed| listed.0.eq_ignore_ascii_case(&login.0))
                || writes(*permission)
        }
        Evidence::Source { permission } => writes(*permission),
        Evidence::SourceWithoutInstallation { association } => association.is_trusted(),
    }
}
