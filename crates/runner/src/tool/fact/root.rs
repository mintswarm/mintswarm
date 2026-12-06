//! `mintswarm-runner tool fact --worktree DIR root`: the writer of an item's root span, from the issue's
//! creation to its landing, and `tool fact --worktree DIR append --repo --issue --base`, which fills a fact's
//! `item` from the issue. Both read the issue through GitHub with the token in `MSW_TOKEN`, and
//! the config at `--base`, through [`item`].
//!
//! ```text
//! root --repo OWNER/NAME --issue N --base COMMIT --outcome merged|decomposed|closed
//!      --end RFC3339 [--landed-by PR] [--require-kind KIND]
//! append --repo OWNER/NAME --issue N --base COMMIT [--json TEXT]
//! ```
//!
//! **`root`** reads the issue, and its parent, then writes the `item_root` span: its start the
//! issue's `created_at`, its end `--end`, `mintswarm.item.outcome` the outcome,
//! `mintswarm.item.landed_by` the PR when given, and, when the issue has a parent, one link of
//! kind `parent` to the parent item's root. It is `live` from `tool`. With `--require-kind` and
//! an issue of another kind it writes nothing, prints `root: skipped (<kind>)` and exits 0;
//! otherwise it prints the root span id.
//!
//! **`append --repo`** reads one JSON object, as plain `append` does, refuses one that already
//! has an `item` member, puts the issue's item in, and appends it as plain `append` does.
//!
//! **Exits.** 0 once written or skipped. 2, with one `fact root: ` or `fact append: ` line on
//! stderr, for wrong arguments, a missing token, a config that cannot be read at the base, an
//! issue that cannot be read or maps to no kind, a fact that does not deserialise or encode, and
//! a journal that cannot be resolved or written. Nothing is written before every read is done.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mintswarm_domain::facts::catalogue::{
    ItemOutcome, LinkKind, Linked, Provenance, ProvenanceKind, ProvenanceSource,
};
use mintswarm_domain::facts::{Fact, Link, LinkTarget, RootFact, kinds};
use mintswarm_domain::tracker::IssueType;
use mintswarm_proto::otlp::Origin;
use mintswarm_rules::exit::{Outcome, Unusable};
use serde_json::Value;

use super::item::{self, Resolved};
use super::{Flags, Stopped, issue_number, parse_value, write_all};
use crate::journal::JournalError;
use crate::tool::run_gates::Env;
use crate::tool::tracker::{read_token, reads, runtime, split_repo};

/// The usage line of `root`.
pub const ROOT_USAGE: &str = "usage: mintswarm-runner tool fact --worktree DIR root --repo OWNER/NAME --issue N \
     --base COMMIT --outcome merged|decomposed|closed --end RFC3339 [--landed-by PR] \
     [--require-kind KIND]";

/// The usage line of `append` with the issue.
pub const APPEND_ISSUE_USAGE: &str = "usage: mintswarm-runner tool fact --worktree DIR append --repo OWNER/NAME \
     --issue N --base COMMIT [--json TEXT]";

/// Where the tracker tools read from: the job's worktree, the environment and the API.
#[derive(Clone, Copy)]
pub struct Tracker<'a> {
    /// The job's worktree, the checkout `--worktree` names, whose repository holds the base
    /// commit.
    pub worktree: &'a Path,
    /// The environment, read for `MSW_TOKEN` only.
    pub env: Env<'a>,
    /// The API the reads go to.
    pub api_base: &'a str,
}

/// The issue `--repo`, `--issue` and `--base` name, with its parent when `with_parent`.
fn read_item(
    flags: &Flags,
    tracker: Tracker<'_>,
    usage: &str,
    with_parent: bool,
) -> Result<(Resolved, Option<u64>), Unusable> {
    let (owner, repo) =
        split_repo(flags.required("--repo")).map_err(|e| Unusable::new(format!("{e}; {usage}")))?;
    let issue = issue_number(flags.required("--issue"))?;
    let config =
        item::base_config(tracker.worktree, flags.required("--base")).map_err(Unusable::new)?;
    let reads = reads(tracker.api_base, owner, repo).map_err(Unusable::new)?;
    let token = read_token(tracker.env).map_err(Unusable::new)?;
    runtime()
        .map_err(Unusable::new)?
        .block_on(async {
            let resolved = item::read(&reads, &token, &config, owner, repo, issue).await?;
            let parent = if with_parent {
                item::parent(&reads, &token, issue).await?
            } else {
                None
            };
            Ok::<_, String>((resolved, parent))
        })
        .map_err(Unusable::new)
}

/// Runs `tool fact root` on `argv`, the arguments after `root`.
pub fn root(
    argv: &[OsString],
    journal: &Result<PathBuf, JournalError>,
    tracker: Tracker<'_>,
    origin: &Origin,
    clock: impl Fn() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let result = write_root(argv, journal, tracker, origin, &clock);
    super::finish("fact root", result, stdout, stderr)
}

fn write_root(
    argv: &[OsString],
    journal: &Result<PathBuf, JournalError>,
    tracker: Tracker<'_>,
    origin: &Origin,
    clock: &impl Fn() -> SystemTime,
) -> Result<Vec<String>, Stopped> {
    let flags = Flags::parse(
        argv,
        &["--repo", "--issue", "--base", "--outcome", "--end"],
        &["--landed-by", "--require-kind"],
        &[],
        ROOT_USAGE,
    )?;
    let outcome: ItemOutcome = parse_value("--outcome", flags.required("--outcome"))?;
    let end = flags.required("--end");
    let end = mintswarm_domain::time::parse_utc_seconds(end)
        .map(|secs| secs.saturating_mul(1_000_000_000))
        .ok_or_else(|| Unusable::new(format!("--end must be YYYY-MM-DDTHH:MM:SSZ: {end:?}")))?;
    let landed_by = flags
        .get("--landed-by")
        .map(issue_number)
        .transpose()
        .map_err(|_| Unusable::new("--landed-by must be a positive decimal integer"))?;
    let require: Option<IssueType> = flags
        .get("--require-kind")
        .map(|kind| parse_value("--require-kind", kind))
        .transpose()?;
    let dir = journal.as_ref().map_err(|e| Unusable::new(e.to_string()))?;
    let (resolved, parent) = read_item(&flags, tracker, ROOT_USAGE, true)?;
    let kind = resolved.item.kind();
    if let Some(required) = require
        && required != kind
    {
        let name = serde_json::to_value(kind)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default();
        return Ok(vec![format!("root: skipped ({name})")]);
    }
    let links = match parent {
        None => Vec::new(),
        Some(number) => {
            let key = resolved.item.key();
            vec![Link {
                linked: Linked {
                    kind: LinkKind::Parent,
                },
                target: LinkTarget {
                    item: item::key(key.owner(), key.repository(), number)
                        .map_err(Unusable::new)?,
                    concerns: None,
                },
                fact: None,
            }]
        }
    };
    let fact = Fact::ItemRoot(RootFact {
        item: resolved.item,
        start: resolved.created_at,
        end,
        links,
        attributes: kinds::ItemRoot {
            provenance: Provenance {
                kind: ProvenanceKind::Live,
                source: ProvenanceSource::Tool,
                gaps: None,
            },
            outcome,
            landed_by,
        },
    });
    write_all(&[fact], dir, origin, clock)
}

/// Runs `tool fact --worktree DIR append --repo ...` on `argv`, the arguments after `append`.
#[allow(
    clippy::too_many_arguments,
    reason = "plain append's inputs and the tracker it reads"
)]
pub fn append_issue(
    argv: &[OsString],
    stdin: &mut impl Read,
    journal: &Result<PathBuf, JournalError>,
    tracker: Tracker<'_>,
    origin: &Origin,
    clock: impl Fn() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let result = write_append_issue(argv, stdin, journal, tracker, origin, &clock);
    super::finish("fact append", result, stdout, stderr)
}

fn write_append_issue(
    argv: &[OsString],
    stdin: &mut impl Read,
    journal: &Result<PathBuf, JournalError>,
    tracker: Tracker<'_>,
    origin: &Origin,
    clock: &impl Fn() -> SystemTime,
) -> Result<Vec<String>, Stopped> {
    let flags = Flags::parse(
        argv,
        &["--repo", "--issue", "--base"],
        &["--json"],
        &[],
        APPEND_ISSUE_USAGE,
    )?;
    let text = match flags.get("--json") {
        Some(text) => text.to_owned(),
        None => {
            let mut text = String::new();
            stdin
                .read_to_string(&mut text)
                .map_err(|e| Unusable::new(format!("$: cannot read stdin: {e}")))?;
            text
        }
    };
    let mut value: Value = serde_json::from_str(&text)
        .map_err(|e| Unusable::new(format!("$: not one JSON value: {e}")))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| Unusable::new("$: not a JSON object"))?;
    if object.contains_key("item") {
        return Err(
            Unusable::new("item: --issue fills the item; the fact must not name one").into(),
        );
    }
    let dir = journal.as_ref().map_err(|e| Unusable::new(e.to_string()))?;
    let (resolved, _) = read_item(&flags, tracker, APPEND_ISSUE_USAGE, false)?;
    let item = serde_json::to_value(&resolved.item)
        .map_err(|e| Unusable::new(format!("cannot write the item: {e}")))?;
    object.insert("item".to_owned(), item);
    let fact = super::checked(&value)?;
    write_all(&[fact], dir, origin, clock)
}
