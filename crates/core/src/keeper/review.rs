//! The keeper's review posting rule: one review on a pull request, pinned to the judged head,
//! that never approves.
//!
//! [`KeeperClient::post_review`] posts the report text as the review's body and one line comment
//! per line text whose finding's position is in the pull request's diff at the judged head,
//! each with its text as given, neutralised on the comment surface for the project's sources;
//! the keeper renders nothing. The event is [`KeeperEvent`], which
//! has only `COMMENT` and `REQUEST_CHANGES`: [`event_for`] asks for changes when a finding is at
//! or above `pipeline.clear`, read at the base commit through the project config loader, and
//! comments otherwise. Before a `COMMENT` review, the keeper's own earlier `CHANGES_REQUESTED`
//! reviews are dismissed with [`DISMISS_MESSAGE`]; every other review is left alone.
//!
//! A finding's position comes from its `location`, read by [`position`] as `path:line` on the
//! new side of the diff; [`right_lines`] gives the new-side lines a file's patch shows. A finding
//! whose position is not in the diff gets no line comment, and stays in the report.
//!
//! [`read_findings`] and [`read_texts`] read the findings document and the line texts a caller
//! is given.

use std::collections::BTreeSet;

use mintswarm_config::{Pins, ProjectConfigError, ReviewClear, load_project_config};
use mintswarm_domain::data_kinds::{IndexedText, TextsData};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::project::ProjectRecord;
use mintswarm_domain::review::Finding;
use mintswarm_domain::source_ref::Surface;
use mintswarm_github::{
    DiffSide, FilePatch, LineComment, Permissions, ReviewEvent, ReviewWrites, is_commit_id,
};
use mintswarm_proto::frontmatter::KindFrontmatter;
use mintswarm_rules::frontmatter;

use crate::keeper::pr::marker_guard;
use crate::keeper_client::{KeeperClient, KeeperError, KeeperLocations};

/// The message the keeper dismisses its own earlier `REQUEST_CHANGES` reviews with.
pub const DISMISS_MESSAGE: &str = "Superseded by the keeper's newer review.";

/// The state GitHub shows on a review that asks for changes.
const CHANGES_REQUESTED: &str = "CHANGES_REQUESTED";

/// What the keeper's review says of the pull request: never an approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeeperEvent {
    /// Comments without approving or asking for changes.
    Comment,
    /// Asks for changes.
    RequestChanges,
}

impl KeeperEvent {
    /// Every event, in the order the event rule names them.
    pub const ALL: [Self; 2] = [Self::Comment, Self::RequestChanges];

    /// The GitHub review event it is sent as.
    pub fn github(self) -> ReviewEvent {
        match self {
            Self::Comment => ReviewEvent::Comment,
            Self::RequestChanges => ReviewEvent::RequestChanges,
        }
    }

    /// Its name in snake case, as `review post` prints it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comment => "comment",
            Self::RequestChanges => "request_changes",
        }
    }
}

/// The review the keeper posted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostedReview {
    /// The review's event.
    pub event: KeeperEvent,
    /// The review's web URL.
    pub url: String,
}

/// Why a review was not posted.
#[derive(Debug, thiserror::Error)]
pub enum ReviewPostError {
    /// A keeper refusal or call failed.
    #[error(transparent)]
    Keeper(#[from] KeeperError),
    /// The project config could not be loaded at the base commit. `keeper` holds the keeper
    /// error a read kept, which the loader's read error stands for.
    #[error("the project config at the base: {error}")]
    Settings {
        /// The loader's refusal.
        error: Box<ProjectConfigError>,
        /// The keeper error a read kept, if any.
        keeper: Option<Box<KeeperError>>,
    },
    /// The project has no repository view for the pull request's repository.
    #[error("{repo} is not a repository of the project")]
    NoRepository {
        /// The repository, `OWNER/NAME`.
        repo: String,
    },
}

/// [`KeeperEvent::RequestChanges`] when a finding's severity is at or above `clear`, by rank,
/// and [`KeeperEvent::Comment`] otherwise, with no findings among them.
pub fn event_for(findings: &[Finding], clear: ReviewClear) -> KeeperEvent {
    if findings
        .iter()
        .any(|finding| clear.must_clear(finding.severity))
    {
        KeeperEvent::RequestChanges
    } else {
        KeeperEvent::Comment
    }
}

/// The position `location` names as `path:line`: a non-empty path, then the digits after the
/// last `:`, a line of at least 1; `None` for anything else.
pub fn position(location: &str) -> Option<(&str, u64)> {
    let (path, line) = location.rsplit_once(':')?;
    if path.is_empty() || line.is_empty() || !line.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let line = line.parse::<u64>().ok().filter(|line| *line >= 1)?;
    Some((path, line))
}

/// The new-side line numbers of the added and context lines of each hunk of `patch`.
pub fn right_lines(patch: &str) -> BTreeSet<u64> {
    let mut lines = BTreeSet::new();
    let mut next: Option<u64> = None;
    for line in patch.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with("@@") {
            next = hunk_start(line);
            continue;
        }
        let Some(number) = next else {
            continue;
        };
        if let Some(b'+' | b' ') = line.as_bytes().first() {
            lines.insert(number);
            next = Some(number + 1);
        }
    }
    lines
}

/// The first new-side line of a hunk header `@@ -a,b +c,d @@`; `None` when it does not read.
fn hunk_start(header: &str) -> Option<u64> {
    let new = header.split(' ').find_map(|part| part.strip_prefix('+'))?;
    let start = new.split(',').next()?;
    start.parse().ok()
}

/// The findings of the review document `text`: its frontmatter's `findings`.
pub fn read_findings(text: &str) -> Result<Vec<Finding>, KeeperError> {
    let document = frontmatter::read(text).map_err(|error| KeeperError::ReviewInput {
        reason: format!("the review: {error}"),
    })?;
    match &document.frontmatter {
        KindFrontmatter::Review(review) => {
            review
                .data
                .findings
                .clone()
                .ok_or_else(|| KeeperError::ReviewInput {
                    reason: "the review holds no findings".to_owned(),
                })
        }
        other => Err(KeeperError::ReviewInput {
            reason: format!("the document is a {}, not a review", other.kind().as_str()),
        }),
    }
}

/// The line texts of the `texts` JSON document `text`.
pub fn read_texts(text: &str) -> Result<Vec<IndexedText>, KeeperError> {
    serde_json::from_str::<TextsData>(text)
        .map(|data| data.texts)
        .map_err(|_| KeeperError::ReviewInput {
            reason: "the line texts are not a texts document".to_owned(),
        })
}

/// One line comment per text in `lines` whose finding's position is in `diff`, on the new side.
fn line_comments(
    findings: &[Finding],
    lines: &[IndexedText],
    diff: &[FilePatch],
) -> Vec<LineComment> {
    lines
        .iter()
        .filter_map(|text| {
            let finding = findings.get(usize::try_from(text.index).ok()?)?;
            let (path, line) = position(&finding.location)?;
            let patch = diff
                .iter()
                .find(|file| file.path == path)?
                .patch
                .as_deref()?;
            right_lines(patch).contains(&line).then(|| LineComment {
                path: path.to_owned(),
                line,
                side: DiffSide::Right,
                body: text.body.clone(),
            })
        })
        .collect()
}

impl KeeperClient {
    /// Posts one review of pull request `pr` pinned to the judged head `head`, as the module doc
    /// describes: `report` is its body, `lines` its line texts, each for the finding of its
    /// index in `findings`, and `pipeline.clear` is read at the base commit `base` from the
    /// project config of `record`.
    ///
    /// A `head` or `base` that is not a full commit id, a report or line text the marker guard
    /// refuses, and a line text for no finding are refused before any token is minted.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is one input the posting rule reads"
    )]
    pub async fn post_review(
        &self,
        pr: PrNumber,
        head: &RevId,
        base: &RevId,
        record: &ProjectRecord,
        findings: &[Finding],
        report: &str,
        lines: &[IndexedText],
    ) -> Result<PostedReview, ReviewPostError> {
        if !is_commit_id(&head.0) || !is_commit_id(&base.0) {
            return Err(KeeperError::Read(RepoReadError::InvalidRev).into());
        }
        marker_guard(report, None)?;
        for text in lines {
            marker_guard(&text.body, None)?;
            let held = usize::try_from(text.index).is_ok_and(|index| index < findings.len());
            if !held {
                return Err(KeeperError::NoFinding { index: text.index }.into());
            }
        }
        let clear = self.review_clear(record, base).await?;
        let event = event_for(findings, clear);
        let permissions = ReviewWrites::permissions().and(Permissions::read(["contents"]));
        let token = self.token(&permissions).await?;
        let pull = self
            .reads
            .read_pull(&token, PrNumber(pr.0))
            .await
            .map_err(KeeperError::PullRead)?;
        let diff = self
            .reads
            .read_diff(&token, &pull.base, head)
            .await
            .map_err(KeeperError::PullRead)?;
        let comments: Vec<_> = line_comments(findings, lines, &diff)
            .into_iter()
            .map(|comment| LineComment {
                body: self.landing.text(&comment.body, Surface::CommentText),
                ..comment
            })
            .collect();
        let report = self.landing.text(report, Surface::CommentText);
        let reviews = ReviewWrites::new(
            &self.api_base,
            &self.owner,
            &self.repo,
            std::sync::Arc::clone(&self.limiter),
        )
        .map_err(KeeperError::from)?
        .with_retry(self.retry);
        if event == KeeperEvent::Comment {
            let listed = self
                .reads
                .read_reviews(&token, PrNumber(pr.0))
                .await
                .map_err(KeeperError::PullRead)?;
            for review in listed.iter().filter(|review| {
                review.author.0.eq_ignore_ascii_case(&self.bot().0)
                    && review.state == CHANGES_REQUESTED
            }) {
                reviews
                    .dismiss(&token, PrNumber(pr.0), review.id, DISMISS_MESSAGE)
                    .await
                    .map_err(KeeperError::PullWrite)?;
            }
        }
        let posted = reviews
            .submit(
                &token,
                pr,
                head,
                event.github(),
                &report,
                &comments,
                self.bot(),
            )
            .await
            .map_err(KeeperError::PullWrite)?;
        Ok(PostedReview {
            event,
            url: posted.url,
        })
    }

    /// `pipeline.clear` of the view of the keeper's repository in `record`'s project config,
    /// loaded at `base` for both the definitions and the settings with the client's App
    /// slug-to-role pairs, if any; `major` when absent.
    async fn review_clear(
        &self,
        record: &ProjectRecord,
        base: &RevId,
    ) -> Result<ReviewClear, ReviewPostError> {
        let repo = format!("{}/{}", self.owner, self.repo);
        let key = record
            .repositories()
            .iter()
            .find(|repository| repository.repository.eq_ignore_ascii_case(&repo))
            .map(|repository| repository.repo_key.clone())
            .ok_or_else(|| ReviewPostError::NoRepository { repo: repo.clone() })?;
        let pins = Pins {
            definitions: base.clone(),
            settings: base.clone(),
        };
        let reader = KeeperLocations::new(self);
        let loaded = load_project_config(&reader, record, &pins, self.apps.as_deref()).await;
        let kept = reader.into_error();
        let config = loaded.map_err(|error| ReviewPostError::Settings {
            error: Box::new(error),
            keeper: kept.map(Box::new),
        })?;
        let view = config
            .view(&key)
            .ok_or(ReviewPostError::NoRepository { repo })?;
        Ok(view.config().review_clear())
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_config::ReviewClear;
    use mintswarm_domain::data_kinds::IndexedText;
    use mintswarm_domain::review::{Finding, Severity};
    use mintswarm_github::{DiffSide, FilePatch, LineComment, ReviewEvent};

    use super::{
        KeeperEvent, event_for, line_comments, position, read_findings, read_texts, right_lines,
    };
    use crate::keeper_client::KeeperError;

    fn finding(id: &str, severity: Severity, location: &str) -> Finding {
        Finding {
            id: id.to_owned(),
            severity,
            location: location.to_owned(),
            claim: "claim".to_owned(),
            evidence: "evidence".to_owned(),
            suggested_fix: "fix".to_owned(),
            route: None,
        }
    }

    #[test]
    fn the_event_has_exactly_comment_and_request_changes() {
        assert_eq!(
            KeeperEvent::ALL,
            [KeeperEvent::Comment, KeeperEvent::RequestChanges]
        );
        let sent: Vec<_> = KeeperEvent::ALL
            .iter()
            .map(|event| match event {
                KeeperEvent::Comment => (event.github(), "comment"),
                KeeperEvent::RequestChanges => (event.github(), "request_changes"),
            })
            .collect();
        assert_eq!(
            sent,
            [
                (ReviewEvent::Comment, "comment"),
                (ReviewEvent::RequestChanges, "request_changes"),
            ]
        );
        for event in KeeperEvent::ALL {
            assert_ne!(event.github(), ReviewEvent::Approve);
        }
    }

    #[test]
    fn the_event_asks_for_changes_at_or_above_the_clear_level() {
        let cases = [
            (
                ReviewClear::Blocker,
                Severity::Blocker,
                KeeperEvent::RequestChanges,
            ),
            (ReviewClear::Blocker, Severity::Major, KeeperEvent::Comment),
            (
                ReviewClear::Major,
                Severity::Major,
                KeeperEvent::RequestChanges,
            ),
            (ReviewClear::Major, Severity::Minor, KeeperEvent::Comment),
            (
                ReviewClear::Minor,
                Severity::Minor,
                KeeperEvent::RequestChanges,
            ),
            (ReviewClear::Minor, Severity::Nit, KeeperEvent::Comment),
            (ReviewClear::Nit, Severity::Nit, KeeperEvent::RequestChanges),
        ];
        for (clear, severity, event) in cases {
            let findings = [finding("f1", severity, "src/a.rs:1")];
            assert_eq!(event_for(&findings, clear), event, "{clear:?} {severity:?}");
        }
        for clear in [ReviewClear::Blocker, ReviewClear::Nit] {
            assert_eq!(event_for(&[], clear), KeeperEvent::Comment);
        }
        let mixed = [
            finding("f1", Severity::Nit, "src/a.rs:1"),
            finding("f2", Severity::Major, "src/a.rs:2"),
        ];
        assert_eq!(
            event_for(&mixed, ReviewClear::Major),
            KeeperEvent::RequestChanges
        );
    }

    #[test]
    fn a_position_is_a_path_and_a_line_after_the_last_colon() {
        assert_eq!(position("src/gear.rs:42"), Some(("src/gear.rs", 42)));
        assert_eq!(position("C:/gear.rs:7"), Some(("C:/gear.rs", 7)));
        for location in [
            "src/gear.rs",
            "src/gear.rs:",
            ":42",
            "src/gear.rs:0",
            "src/gear.rs:12-14",
            "src/gear.rs:+3",
            "the whole crate",
        ] {
            assert_eq!(position(location), None, "{location}");
        }
    }

    #[test]
    fn right_lines_are_the_added_and_context_lines_of_each_hunk() {
        let patch = "@@ -1,4 +1,5 @@\n fn a() {\n-    old();\n+    new();\n+    more();\n }\n\
                     \\ No newline at end of file\n@@ -20,3 +21,2 @@ fn b() {\n context\n-gone\n tail";
        let lines: Vec<u64> = right_lines(patch).into_iter().collect();
        assert_eq!(lines, [1, 2, 3, 4, 21, 22]);
        assert!(right_lines("").is_empty());
    }

    #[test]
    fn a_line_comment_is_made_only_where_the_position_is_in_the_diff() {
        let findings = [
            finding("f1", Severity::Major, "src/gear.rs:2"),
            finding("f2", Severity::Nit, "src/gear.rs:40"),
            finding("f3", Severity::Nit, "assets/gear.png:1"),
            finding("f4", Severity::Nit, "the whole crate"),
        ];
        let diff = [
            FilePatch {
                path: "src/gear.rs".to_owned(),
                patch: Some("@@ -1,2 +1,3 @@\n a\n+b\n c".to_owned()),
            },
            FilePatch {
                path: "assets/gear.png".to_owned(),
                patch: None,
            },
        ];
        let lines: Vec<_> = (0..4)
            .map(|index| IndexedText {
                index,
                body: format!("text {index}"),
            })
            .collect();
        assert_eq!(
            line_comments(&findings, &lines, &diff),
            [LineComment {
                path: "src/gear.rs".to_owned(),
                line: 2,
                side: DiffSide::Right,
                body: "text 0".to_owned(),
            }]
        );
    }

    #[test]
    fn the_inputs_read_a_review_and_a_texts_document_only() {
        let review = "---\nstatus: complete\nartefact: review\nquestions: []\nreason: \"\"\n\
                      findings:\n  - {id: f1, severity: major, location: \"src/a.rs:3\", \
                      claim: c, evidence: e, suggested_fix: s}\n---\n# Review\n";
        let findings = read_findings(review).expect("a review");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, Severity::Major);
        let error = read_findings("# Not a document\n").expect_err("no frontmatter");
        assert!(matches!(error, KeeperError::ReviewInput { .. }));
        assert!(error.before_request());
        let texts = read_texts(r#"{"texts": [{"index": 0, "body": "Fix it."}]}"#).expect("texts");
        assert_eq!(texts[0].body, "Fix it.");
        assert!(matches!(
            read_texts("[]"),
            Err(KeeperError::ReviewInput { .. })
        ));
    }
}
