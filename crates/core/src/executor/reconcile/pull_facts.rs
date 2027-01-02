//! The facts of a `reconcile_pull` run: `pr_opened` on the item a pull request's row links to,
//! and `pr_reverted` on the item of the pull request a merged revert pull request undoes, as
//! plane facts, never on a pull request's own number.
//!
//! - **Writer.** [`PullFactWriter`] holds the plane's [`Origin`] and the bot logins of the
//!   factory's Apps, the bee and the keeper.
//! - **Author.** [`authored_by`] classes a pull request's author as `factory` when its login is
//!   one of those, ignoring ASCII case, and as `human` otherwise, an absent author included.
//! - **Revert.** [`reverted_pr`] reads the pull request a body reverts from the line
//!   `Reverts <owner>/<repo>#<number>` that GitHub writes.
//! - **Facts.** [`pr_opened`] is timed at the pull request's `created_at`, and [`pr_reverted`]
//!   at the reverting pull request's `merged_at`, both GitHub's stamps, so a rerun writes the
//!   same bytes for the same writer. A missing or unreadable time builds no fact, with a warning.

use mintswarm_domain::facts::catalogue::{Pr, PrAuthor, Provenance};
use mintswarm_domain::facts::{Fact, Item, LogFact, kinds};
use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::Login;
use mintswarm_proto::otlp::{Export, Origin};

use crate::facts::plane::plane_fact;

/// What a `reconcile_pull` run writes its facts with.
#[derive(Clone, Debug)]
pub struct PullFactWriter {
    /// The plane process as the facts' writer.
    pub origin: Origin,
    /// The bot logins of the bee and the keeper, whose pull requests the factory authored.
    pub factory: Vec<Login>,
}

/// `factory` when `author` is one of the `factory` logins, ignoring ASCII case, and `human`
/// otherwise, an absent author included.
pub fn authored_by(author: Option<&Login>, factory: &[Login]) -> PrAuthor {
    match author {
        Some(author)
            if factory
                .iter()
                .any(|bot| bot.0.eq_ignore_ascii_case(&author.0)) =>
        {
            PrAuthor::Factory
        }
        _ => PrAuthor::Human,
    }
}

/// The pull request `body` reverts: `N` when one of its lines, without trailing white space,
/// is exactly `Reverts <repository>#N`, with `repository` compared ignoring ASCII case and `N` a
/// positive decimal number. Any other body gives none.
pub fn reverted_pr(body: &str, repository: &str) -> Option<PrNumber> {
    body.lines().find_map(|line| {
        let rest = line.trim_end().strip_prefix("Reverts ")?;
        let (named, number) = rest.rsplit_once('#')?;
        if !named.eq_ignore_ascii_case(repository)
            || number.is_empty()
            || !number.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        number
            .parse::<u64>()
            .ok()
            .filter(|number| *number > 0)
            .map(PrNumber)
    })
}

/// The `pr_opened` of pull request `pr` on `item`, opened by `author` at `created_at`.
pub fn pr_opened(
    writer: &PullFactWriter,
    item: Item,
    pr: &PrNumber,
    author: Option<&Login>,
    created_at: &str,
) -> Option<Export> {
    let time = nanos("pr_opened", pr, Some(created_at))?;
    let pr = Pr {
        number: pr.0,
        authored_by: authored_by(author, &writer.factory),
    };
    build(writer, "pr_opened", item, |item, provenance| {
        Fact::PrOpened(LogFact {
            item,
            time,
            concerns: None,
            attributes: kinds::PrOpened { provenance, pr },
        })
    })
}

/// The `pr_reverted` of pull request `reverted`, opened by `reverted_author`, on `item`: the
/// pull request `revert_pr` undid it, merged at `merged_at`.
pub fn pr_reverted(
    writer: &PullFactWriter,
    item: Item,
    reverted: &PrNumber,
    reverted_author: Option<&Login>,
    revert_pr: &PrNumber,
    merged_at: Option<&str>,
) -> Option<Export> {
    let time = nanos("pr_reverted", revert_pr, merged_at)?;
    let pr = Pr {
        number: reverted.0,
        authored_by: authored_by(reverted_author, &writer.factory),
    };
    let revert_pr = revert_pr.0;
    build(writer, "pr_reverted", item, |item, provenance| {
        Fact::PrReverted(LogFact {
            item,
            time,
            concerns: None,
            attributes: kinds::PrReverted {
                provenance,
                pr,
                revert_pr,
            },
        })
    })
}

/// GitHub's time `text` in Unix nanoseconds; `None`, with a warning naming `fact` and `pr`,
/// when it is missing or unreadable.
fn nanos(fact: &str, pr: &PrNumber, text: Option<&str>) -> Option<u64> {
    let seconds = text.and_then(parse_utc_seconds);
    if seconds.is_none() {
        tracing::warn!(target: "reconcile_pull", fact, number = pr.0, time = text,
            "the pull request's time is missing or unreadable; the fact is not written");
    }
    seconds.map(|seconds| seconds.saturating_mul(1_000_000_000))
}

/// The export request of the fact `make` builds on `item`, written by `writer`; `None`, with a
/// warning, when it does not build.
fn build(
    writer: &PullFactWriter,
    fact: &str,
    item: Item,
    make: impl FnOnce(Item, Provenance) -> Fact,
) -> Option<Export> {
    match plane_fact(&writer.origin, item, make) {
        Ok(export) => Some(export),
        Err(error) => {
            tracing::warn!(target: "reconcile_pull", fact, %error, "a pull fact did not build");
            None
        }
    }
}
