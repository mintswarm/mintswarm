//! The re-classification of an implementation issue as a plan when its analysis proposes a
//! split, and the check that a parent may have children filed under it, as the keeper.
//!
//! [`read_split`] reads the analysis's `split` through the one frontmatter reader.
//! [`mapping_kinds`] reads the kinds of the tracker's mapping at a base commit through
//! [`load_tracker_mapping`], over [`KeeperLocations`], so the types come from the mapping at that
//! commit and never from a worktree. Kinds read from labels are refused: only issue types are
//! written.
//!
//! [`split`] re-types an issue of the implementation type as the plan type, checks GitHub took
//! the type, and posts one comment opened by [`MARKER`] as the keeper. On an issue of the plan
//! type already it writes no type, and posts the comment only when no comment, by any author,
//! holds the marker, so a re-run after a failed comment finishes the re-classification and a
//! later re-run writes nothing. An issue of any other type, or of none, is refused before any
//! write. [`report`] gives the lines the caller prints. [`check_parent`] passes a parent of the
//! plan or the design type.

use mintswarm_config::{ProjectConfigError, TrackerMapping, load_tracker_mapping};
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::project::ProjectRecord;
use mintswarm_domain::tracker::{IssueType, KindSource, Kinds};
use mintswarm_domain::{AnalysisSplit, ArtefactKind};
use mintswarm_proto::frontmatter::KindFrontmatter;
use mintswarm_rules::frontmatter;

use crate::keeper_client::{KeeperClient, KeeperError, KeeperLocations};

/// The marker line that opens a re-classification comment.
pub const MARKER: &str = "<!-- mintswarm: reclassified -->";

/// The pipeline-state text of a re-classified issue.
pub const STATE: &str = "Decomposing (re-classified as plan)";

/// Why an analysis gives no split to act on.
#[derive(Debug, thiserror::Error)]
pub enum SplitError {
    /// The frontmatter reader refused the document.
    #[error("the analysis: {0}")]
    Frontmatter(#[from] frontmatter::ReadError),
    /// The document is another kind's.
    #[error("the document is a {}, not an analysis", .0.as_str())]
    NotAnalysis(ArtefactKind),
    /// The analysis frontmatter holds no `split`, as a failed analysis may leave it out.
    #[error("the analysis frontmatter holds no split")]
    NoSplit,
}

/// Why a re-classification or a parent check did not finish.
#[derive(Debug, thiserror::Error)]
pub enum ReclassifyError {
    /// The project has no tracker on the repository.
    #[error("{repo} is the repository of no tracker of the project")]
    NoTracker {
        /// The repository, `OWNER/NAME`.
        repo: String,
    },
    /// The tracker's mapping could not be loaded at the base commit. `keeper` holds the keeper
    /// error a read kept, which the loader's read error stands for.
    #[error("the tracker mapping at the base: {error}")]
    Mapping {
        /// The loader's error.
        error: Box<ProjectConfigError>,
        /// The keeper error behind it, when a read kept one.
        keeper: Option<Box<KeeperError>>,
    },
    /// The mapping's `kinds` block is refused.
    #[error("{document} at the base: {error}")]
    MappingDocument {
        /// The mapping document's name.
        document: String,
        /// What is wrong, with its key path.
        error: mintswarm_config::Error,
    },
    /// The mapping has no `kinds`.
    #[error("the tracker mapping at the base has no kinds")]
    NoKinds,
    /// The mapping reads kinds from labels, and only issue types are written.
    #[error("the tracker mapping at the base reads kinds from labels; only issue types are set")]
    KindLabels,
    /// The mapping names no issue type for a kind the action needs.
    #[error("the tracker mapping at the base names no issue type for the {} kind", kind_name(*.0))]
    KindNotMapped(IssueType),
    /// The issue is neither of the implementation type nor of the plan type.
    #[error(
        "#{issue} has type {}, not {implementation}; only an implementation issue is re-classified",
        found.as_deref().unwrap_or("none")
    )]
    NotImplementation {
        /// The issue.
        issue: u64,
        /// Its type, `None` when it has none.
        found: Option<String>,
        /// The implementation type.
        implementation: String,
    },
    /// The parent is neither of the plan type nor of the design type.
    #[error(
        "refusing to file children under #{issue}: type {} is neither {plan} nor {design}",
        found.as_deref().unwrap_or("none")
    )]
    NotAParent {
        /// The parent.
        issue: u64,
        /// Its type, `None` when it has none.
        found: Option<String>,
        /// The plan type.
        plan: String,
        /// The design type.
        design: String,
    },
    /// A keeper call failed, a type GitHub did not take among them.
    #[error(transparent)]
    Keeper(#[from] KeeperError),
}

/// A finished re-classification: the old and new types, and the comment's URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reclassified {
    /// The implementation type.
    pub old: String,
    /// The plan type.
    pub new: String,
    /// The URL of the comment holding [`MARKER`].
    pub link: String,
}

/// The split of the analysis `text`, read through the one frontmatter reader, which checks it:
/// the reason is `components`, `other` or `none`, a proposed split has another reason than
/// `none` and a finding, and absent components read as none.
pub fn read_split(text: &str) -> Result<AnalysisSplit, SplitError> {
    let document = frontmatter::read(text)?;
    match document.frontmatter {
        KindFrontmatter::Analysis(analysis) => analysis.data.split.ok_or(SplitError::NoSplit),
        other => Err(SplitError::NotAnalysis(other.kind())),
    }
}

/// The issue-type kinds of the mapping of `record`'s tracker on `repo`, read at the settings
/// commit `base` as the keeper. Kinds read from labels, and a mapping without kinds, are
/// refused.
pub async fn mapping_kinds(
    keeper: &KeeperClient,
    record: &ProjectRecord,
    repo: &str,
    base: &RevId,
) -> Result<Kinds, ReclassifyError> {
    let tracker = record
        .trackers()
        .iter()
        .find(|tracker| tracker.locator.eq_ignore_ascii_case(repo))
        .ok_or_else(|| ReclassifyError::NoTracker {
            repo: repo.to_owned(),
        })?;
    let reader = KeeperLocations::new(keeper);
    let loaded = load_tracker_mapping(&reader, record, &tracker.tracker_key, base).await;
    let kept = reader.into_error();
    let document = loaded.map_err(|error| ReclassifyError::Mapping {
        error: Box::new(error),
        keeper: kept.map(Box::new),
    })?;
    let mapping = TrackerMapping::from_document(document.typed()).map_err(|error| {
        ReclassifyError::MappingDocument {
            document: document.source().name.clone(),
            error,
        }
    })?;
    let kinds = mapping.kinds().ok_or(ReclassifyError::NoKinds)?;
    if kinds.source() == KindSource::Labels {
        return Err(ReclassifyError::KindLabels);
    }
    Ok(kinds.clone())
}

/// Re-classifies `issue` as the plan type of `kinds` for the proposed split `split`, whose
/// analysis is at `url`, as the module doc describes.
pub async fn split(
    keeper: &KeeperClient,
    issue: IssueNumber,
    split: &AnalysisSplit,
    url: &str,
    kinds: &Kinds,
) -> Result<Reclassified, ReclassifyError> {
    let implementation = type_name(kinds, IssueType::Implementation)?;
    let plan = type_name(kinds, IssueType::Plan)?;
    let current = keeper.read_issue_type(issue.clone()).await?;
    let body = comment_body(implementation, plan, split, url);
    if current.as_deref() == Some(plan) {
        let link = match keeper.find_marked_comment(issue.clone(), MARKER).await? {
            Some(comment) => comment.url,
            None => keeper.post_comment(issue, &body).await?.url,
        };
        return Ok(reclassified(implementation, plan, link));
    }
    if current.as_deref() != Some(implementation) {
        return Err(ReclassifyError::NotImplementation {
            issue: issue.0,
            found: current,
            implementation: implementation.to_owned(),
        });
    }
    keeper.set_issue_type(issue.clone(), plan).await?;
    let link = keeper.post_comment(issue, &body).await?.url;
    Ok(reclassified(implementation, plan, link))
}

/// Checks that `issue` is of the plan or the design type of `kinds`, and gives the line that
/// says so; otherwise [`ReclassifyError::NotAParent`].
pub async fn check_parent(
    keeper: &KeeperClient,
    issue: IssueNumber,
    kinds: &Kinds,
) -> Result<String, ReclassifyError> {
    let plan = type_name(kinds, IssueType::Plan)?;
    let design = type_name(kinds, IssueType::Design)?;
    let current = keeper.read_issue_type(issue.clone()).await?;
    match current.as_deref() {
        Some(name) if name == plan || name == design => Ok(parent_line(issue.0, name)),
        _ => Err(ReclassifyError::NotAParent {
            issue: issue.0,
            found: current,
            plan: plan.to_owned(),
            design: design.to_owned(),
        }),
    }
}

/// The line a parent that passes gives.
pub fn parent_line(issue: u64, name: &str) -> String {
    format!("#{issue} is a {name} issue: children may be filed under it")
}

/// The body of the re-classification comment from `old` to `new` for `split`, whose analysis
/// is at `url`.
pub fn comment_body(old: &str, new: &str, split: &AnalysisSplit, url: &str) -> String {
    let components = if split.components.is_empty() {
        "(none named)".to_owned()
    } else {
        split
            .components
            .iter()
            .map(|component| format!("`{component}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    [
        MARKER.to_owned(),
        format!(
            "Re-classified from `{old}` to `{new}`: the analysis proposes splitting this issue, \
             so it goes to decomposition as a plan issue."
        ),
        String::new(),
        format!("- **Reason:** {}", split.reason.as_str()),
        format!("- **Components:** {components}"),
        format!("- **Finding:** {}", split.finding),
        format!("- **Analysis:** {url}"),
    ]
    .join("\n")
}

/// The lines a re-classification from `old` to `new` for `finding` prints, each ending in LF:
/// the kind, the state, the comment's URL and the package line. Without `link` there is no
/// comment line, and the package line names no URL.
pub fn report(old: &str, new: &str, finding: &str, link: Option<&str>) -> String {
    let mut lines = format!("kind: plan\nstate: {STATE}\n");
    match link {
        Some(link) => {
            lines.push_str(&format!("comment: {link}\n"));
            lines.push_str(&format!(
                "package: Re-classified from {old} to {new}: {finding} ({link})\n"
            ));
        }
        None => lines.push_str(&format!(
            "package: Re-classified from {old} to {new}: {finding}\n"
        )),
    }
    lines
}

/// The issue type `kinds` names for `kind`, or [`ReclassifyError::KindNotMapped`].
fn type_name(kinds: &Kinds, kind: IssueType) -> Result<&str, ReclassifyError> {
    kinds
        .name_of(kind)
        .ok_or(ReclassifyError::KindNotMapped(kind))
}

fn reclassified(old: &str, new: &str, link: String) -> Reclassified {
    Reclassified {
        old: old.to_owned(),
        new: new.to_owned(),
        link,
    }
}

/// The kind's name as the mapping's `kinds` keys it.
fn kind_name(kind: IssueType) -> &'static str {
    match kind {
        IssueType::Design => "design",
        IssueType::Plan => "plan",
        IssueType::Implementation => "implementation",
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::{AnalysisSplit, ArtefactKind, SplitReason};

    use super::{SplitError, comment_body, parent_line, read_split, report};

    const URL: &str = "https://github.com/octo/widgets/issues/7/artifacts/1";
    const LINK: &str = "https://github.com/octo/widgets/issues/7#issuecomment-9";

    fn proposed() -> AnalysisSplit {
        AnalysisSplit {
            proposed: true,
            reason: SplitReason::Components,
            components: vec!["core".to_owned(), "docs".to_owned()],
            finding: "two independent changes".to_owned(),
        }
    }

    /// An analysis frontmatter with `split` as its split line, or none when it is empty.
    fn analysis(split: &str) -> String {
        format!(
            "---\nstatus: complete\nartefact: analysis\nquestions: []\nreason: \"\"\n{split}\
             size: {{value: S, reasons: [\"small\"]}}\nshort_title: Reclassify Split\n\
             glossary: {{terms: [], remove: []}}\n---\n\
             # Analysis\n"
        )
    }

    #[test]
    fn the_comment_names_both_types_and_the_split() {
        let body = comment_body("Task", "Plan", &proposed(), URL);
        assert_eq!(
            body,
            "<!-- mintswarm: reclassified -->\n\
             Re-classified from `Task` to `Plan`: the analysis proposes splitting this issue, so \
             it goes to decomposition as a plan issue.\n\
             \n\
             - **Reason:** components\n\
             - **Components:** `core`, `docs`\n\
             - **Finding:** two independent changes\n\
             - **Analysis:** https://github.com/octo/widgets/issues/7/artifacts/1"
        );
        let none = AnalysisSplit {
            components: Vec::new(),
            ..proposed()
        };
        assert!(
            comment_body("Task", "Plan", &none, URL).contains("- **Components:** (none named)")
        );
    }

    #[test]
    fn a_report_with_a_link_prints_four_lines() {
        assert_eq!(
            report("Task", "Plan", "two changes", Some(LINK)),
            format!(
                "kind: plan\nstate: Decomposing (re-classified as plan)\ncomment: {LINK}\n\
                 package: Re-classified from Task to Plan: two changes ({LINK})\n"
            )
        );
    }

    #[test]
    fn a_report_without_a_link_prints_no_comment_line() {
        assert_eq!(
            report("Task", "Plan", "two changes", None),
            "kind: plan\nstate: Decomposing (re-classified as plan)\n\
             package: Re-classified from Task to Plan: two changes\n"
        );
    }

    #[test]
    fn a_parent_that_passes_says_so() {
        assert_eq!(
            parent_line(12, "Design"),
            "#12 is a Design issue: children may be filed under it"
        );
    }

    #[test]
    fn a_proposed_split_is_read() {
        let text = analysis(
            "split: {proposed: true, reason: components, components: [core, docs], \
             finding: two independent changes}\n",
        );
        assert_eq!(read_split(&text).unwrap(), proposed());
    }

    #[test]
    fn each_unusable_analysis_is_refused() {
        assert!(matches!(
            read_split("# no frontmatter\n"),
            Err(SplitError::Frontmatter(_))
        ));
        let bad = analysis("split: {proposed: true, reason: none, finding: x}\n");
        assert!(matches!(read_split(&bad), Err(SplitError::Frontmatter(_))));
        let plan = "---\nstatus: complete\nartefact: handoff\nquestions: []\nreason: \"\"\n\
                    verification: []\n---\n# Handoff\n";
        assert!(matches!(
            read_split(plan),
            Err(SplitError::NotAnalysis(ArtefactKind::Handoff))
        ));
        let failed = "---\nstatus: failed\nartefact: analysis\nquestions: []\n\
                      reason: \"it broke\"\n---\n# Analysis\n";
        assert!(matches!(read_split(failed), Err(SplitError::NoSplit)));
    }
}
