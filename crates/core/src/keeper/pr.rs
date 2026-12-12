//! The keeper's pull request operations, as [`KeeperClient`] methods: a PR snapshot for the CLA
//! check, a label added with the re-add rule or removed, a check run set on the pull request's
//! head or on a given commit of it, a comment posted keyed or unkeyed, with the marker guard on external text, the pull
//! request closed or reopened, and its workflow runs that wait for approval on a head approved.
//!
//! [`KeeperClient::pr_snapshot`] composes five reads under one token for their read
//! permissions. [`KeeperClient::add_label`] adds a label the item does not carry, leaves one the
//! keeper's bot added last, and removes and adds again one another sender added last, so its
//! `labeled` event is the keeper's. [`KeeperClient::remove_label`] writes nothing when the label
//! is absent. [`KeeperClient::set_check_run`] posts on the head, or on a given commit that is
//! the head or one the head descends from and the base branch does not contain, with a given
//! title decoded, trimmed and put on one line or the state's fixed title, and writes nothing
//! when the run already holds the name, commit, state and content, and its annotation count
//! covers the content's annotations. [`KeeperClient::post_pr_comment`] edits the keeper's comment
//! carrying the key's marker in place, writing nothing on an equal body, or posts one.
//! [`KeeperClient::close_pr`] and [`KeeperClient::reopen_pr`] set the pull request's state, a
//! reopen GitHub refuses coming back as [`ReopenOutcome::Refused`].
//! [`KeeperClient::approve_workflow_runs`] approves the runs of a given head that wait for
//! approval, in listed order, and reads no pull request.
//!
//! [`marker_guard`] refuses a text holding a line opening `<!-- mintswarm:` other than the
//! operation's own marker. It applies to external comment text and to a check run's title,
//! each line of it before the breaks become spaces, summary, text and every annotation's title
//! and message.

use std::num::NonZeroU64;

use mintswarm_domain::cla::{LabelEvent, LabelEventKind, PrSnapshot};
use mintswarm_domain::data_kinds::{CommentRefData, WorkflowRun, WorkflowRunsData};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{Comment, Login, PullDetail};
use mintswarm_github::{
    CheckRunContent, CheckRunState, CheckRunWrite, CheckRunWrites, CompareStatus, Comparison,
    EditHistoryReads, LabelEventReads, LabelWrites, Permissions, PullCommitReads, PullRequestReads,
    PullStateWrites, ReadError, ReopenOutcome, Token, WaitingRun, WorkflowRuns, is_commit_id,
    normalised_body,
};
use mintswarm_rules::template::decode;

use crate::keeper_client::{KeeperClient, KeeperError};
use crate::tracker::github::GitHubTrackerError;

/// The start of every mintswarm marker line.
const MARKER_OPENING: &str = "<!-- mintswarm:";

/// What a label operation did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelChange {
    /// The label was not on the item, and was added.
    Added,
    /// Another sender added the label last, so it was removed and added again.
    Readded,
    /// The label was on the item, and was removed.
    Removed,
    /// Nothing was written: the keeper added the label last, or the label to remove is absent.
    Unchanged,
}

/// The marker line key `key` opens a comment with: `<!-- mintswarm: KEY -->`.
pub fn key_marker(key: &str) -> String {
    format!("{MARKER_OPENING} {key} -->")
}

/// Refuses `text` when one of its lines, split at LF and trimmed, opens `<!-- mintswarm:` and
/// is not `own`, the marker the posting operation adds itself; `None` allows no marker line.
pub fn marker_guard(text: &str, own: Option<&str>) -> Result<(), KeeperError> {
    let foreign = text
        .split('\n')
        .map(str::trim)
        .find(|line| line.starts_with(MARKER_OPENING) && Some(*line) != own);
    match foreign {
        Some(line) => Err(KeeperError::MarkerGuard {
            line: line.to_owned(),
        }),
        None => Ok(()),
    }
}

/// Runs the [`marker_guard`], with no own marker, over every text of a check run's `content`:
/// its summary, its text, and each annotation's title and message.
fn guard_check_run(content: &CheckRunContent) -> Result<(), KeeperError> {
    marker_guard(&content.summary, None)?;
    if let Some(text) = &content.text {
        marker_guard(text, None)?;
    }
    for annotation in &content.annotations {
        if let Some(title) = &annotation.title {
            marker_guard(title, None)?;
        }
        marker_guard(&annotation.message, None)?;
    }
    Ok(())
}

/// The check run title for `state`: a fixed line per state.
pub fn state_title(state: CheckRunState) -> &'static str {
    match state {
        CheckRunState::InProgress => "In progress",
        CheckRunState::Success => "Passed",
        CheckRunState::Failure => "Failed",
        CheckRunState::ActionRequired => "Action required",
        CheckRunState::Neutral => "Neutral",
        CheckRunState::Skipped => "Skipped",
    }
}

/// The title a check run in `state` is sent with: `title` decoded from the escaping table's
/// entities in one pass, trimmed, and put on one line, each CRLF, LF or bare CR a space; with
/// no `title`, [`state_title`]. A title blank once decoded and trimmed is
/// [`KeeperError::BlankTitle`], and the [`marker_guard`], with no own marker, runs on each line
/// of the decoded, trimmed title and on the title as sent.
pub fn check_title(title: Option<&str>, state: CheckRunState) -> Result<String, KeeperError> {
    let Some(title) = title else {
        return Ok(state_title(state).to_owned());
    };
    let decoded = decode(title);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return Err(KeeperError::BlankTitle);
    }
    let lines = trimmed.replace("\r\n", "\n").replace('\r', "\n");
    marker_guard(&lines, None)?;
    let sent = lines.replace('\n', " ");
    marker_guard(&sent, None)?;
    Ok(sent)
}

/// Whether the newest `labeled` event for `label` (names compared without regard to case) was
/// made by `bot`, its actor compared ASCII case-insensitively. No such event, or one without an
/// actor, is another sender's. The event's App is not consulted.
fn added_last_by(events: &[LabelEvent], label: &str, bot: &Login) -> bool {
    events
        .iter()
        .rev()
        .find(|event| event.kind == LabelEventKind::Labeled && same_label(&event.label, label))
        .and_then(|event| event.actor.as_ref())
        .is_some_and(|actor| actor.0.eq_ignore_ascii_case(&bot.0))
}

/// Whether two label names name one label, as GitHub matches them: without regard to case.
fn same_label(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// `body` opened by `marker` and LF, unless its first line, trimmed, already is it.
fn opened_by(body: &str, marker: &str) -> String {
    let first = body.split('\n').next().unwrap_or_default();
    if first.trim() == marker {
        body.to_owned()
    } else {
        format!("{marker}\n{body}")
    }
}

/// `run` as a [`WorkflowRun`], its name empty when GitHub gives none; an id of zero is
/// [`KeeperError::Unexpected`].
fn workflow_run(run: WaitingRun) -> Result<WorkflowRun, KeeperError> {
    let id = NonZeroU64::new(run.id).ok_or_else(|| KeeperError::Unexpected {
        endpoint: run.url.clone(),
    })?;
    Ok(WorkflowRun {
        id,
        name: run.name.unwrap_or_default(),
        url: run.url,
    })
}

/// `comment` as a [`CommentRefData`]; an id of zero is [`KeeperError::Unexpected`].
fn comment_ref(comment: Comment) -> Result<CommentRefData, KeeperError> {
    let id = NonZeroU64::new(comment.id).ok_or_else(|| KeeperError::Unexpected {
        endpoint: comment.url.clone(),
    })?;
    Ok(CommentRefData {
        id,
        url: comment.url,
    })
}

impl KeeperClient {
    /// The PR snapshot of `pr`: the pull request, its commits, its description's edit history,
    /// its comments with their histories, and its timeline label events, read under one token
    /// for the five reads' permissions.
    pub async fn pr_snapshot(&self, pr: PrNumber) -> Result<PrSnapshot, KeeperError> {
        let permissions = PullRequestReads::permissions()
            .and(PullCommitReads::permissions())
            .and(EditHistoryReads::permissions())
            .and(LabelEventReads::permissions());
        let token = self.token(&permissions).await?;
        let (owner, repo, base) = (&self.owner, &self.repo, &self.api_base);
        let pulls = PullRequestReads::new(base, owner, repo)?.with_retry(self.retry);
        let commits = PullCommitReads::new(base, owner, repo)?.with_retry(self.retry);
        let history = EditHistoryReads::new(base, owner, repo)?.with_retry(self.retry);
        let events = LabelEventReads::new(base, owner, repo)?.with_retry(self.retry);
        let pull_request = pulls
            .read(&token, PrNumber(pr.0))
            .await
            .map_err(KeeperError::PullRead)?;
        let listed = commits
            .read(&token, PrNumber(pr.0))
            .await
            .map_err(KeeperError::PullRead)?;
        let body_history = history
            .read_pull_body(&token, PrNumber(pr.0))
            .await
            .map_err(KeeperError::PullRead)?;
        let comments = pulls
            .read_comments(&token, PrNumber(pr.0))
            .await
            .map_err(KeeperError::PullRead)?;
        let label_events = events
            .read(&token, PrNumber(pr.0))
            .await
            .map_err(KeeperError::PullRead)?;
        Ok(PrSnapshot {
            pull_request,
            commits: listed.commits,
            commits_total: listed.total,
            commits_truncated: listed.truncated,
            body_history,
            comments,
            label_events,
        })
    }

    /// Adds `label` to `item`, an issue or a pull request, with the re-add rule: a label the
    /// item does not carry is added; one whose newest `labeled` event the keeper's bot made is
    /// left as it is; one another sender added last is removed and added again.
    pub async fn add_label(
        &self,
        item: IssueNumber,
        label: &str,
    ) -> Result<LabelChange, KeeperError> {
        let token = self
            .token(&LabelWrites::permissions().and(LabelEventReads::permissions()))
            .await?;
        let labels = self.label_writes()?;
        let present = labels
            .labels(&token, IssueNumber(item.0))
            .await
            .map_err(KeeperError::Labels)?;
        if !present.iter().any(|name| same_label(name, label)) {
            labels
                .add(&token, IssueNumber(item.0), &[label])
                .await
                .map_err(KeeperError::Labels)?;
            return Ok(LabelChange::Added);
        }
        let events = LabelEventReads::new(&self.api_base, &self.owner, &self.repo)?
            .with_retry(self.retry)
            .read(&token, PrNumber(item.0))
            .await
            .map_err(KeeperError::PullRead)?;
        if added_last_by(&events, label, self.bot()) {
            return Ok(LabelChange::Unchanged);
        }
        labels
            .remove(&token, IssueNumber(item.0), label)
            .await
            .map_err(KeeperError::Labels)?;
        labels
            .add(&token, IssueNumber(item.0), &[label])
            .await
            .map_err(KeeperError::Labels)?;
        Ok(LabelChange::Readded)
    }

    /// Removes `label` from `item`, an issue or a pull request; a label the item does not carry
    /// writes nothing.
    pub async fn remove_label(
        &self,
        item: IssueNumber,
        label: &str,
    ) -> Result<LabelChange, KeeperError> {
        let token = self.token(&LabelWrites::permissions()).await?;
        let labels = self.label_writes()?;
        let present = labels
            .labels(&token, IssueNumber(item.0))
            .await
            .map_err(KeeperError::Labels)?;
        if !present.iter().any(|name| same_label(name, label)) {
            return Ok(LabelChange::Unchanged);
        }
        labels
            .remove(&token, IssueNumber(item.0), label)
            .await
            .map_err(KeeperError::Labels)?;
        Ok(LabelChange::Removed)
    }

    /// Sets the keeper's check run `name` on pull request `pr` to `state` with `content`, on
    /// `commit` or, with none, on the pull request's current head; a run that already holds
    /// them and whose annotation count covers the content's annotations is left as it is. The
    /// run's title is [`check_title`] of `title` and `state`, and `content`'s own title is not
    /// sent.
    ///
    /// A given `commit` must be a commit of the pull request: its head, or a commit the head
    /// descends from (`compare/{commit}...{head}` is `ahead` or `identical`) that its base
    /// branch does not contain (`compare/{base}...{commit}` is ahead by at least one). Any
    /// other commit, one GitHub does not know among them, is [`KeeperError::NotPrCommit`]. The
    /// head is taken without the two reads, and a write with a commit mints its token with
    /// `contents` read as well.
    ///
    /// The marker guard, with no own marker, over the title, the summary, the text and every
    /// annotation's title and message, [`CheckRunContent::check`], and a `commit` that is not
    /// a full commit id run before any token is minted or the pull request read: any refusal
    /// is before any request. The head and base come from GitHub's own read of the pull
    /// request.
    pub async fn set_check_run(
        &self,
        pr: PrNumber,
        name: &str,
        state: CheckRunState,
        commit: Option<&RevId>,
        title: Option<&str>,
        content: &CheckRunContent,
    ) -> Result<CheckRunWrite, KeeperError> {
        guard_check_run(content)?;
        let content = CheckRunContent {
            title: check_title(title, state)?,
            ..content.clone()
        };
        content.check().map_err(KeeperError::CheckRun)?;
        if commit.is_some_and(|commit| !is_commit_id(&commit.0)) {
            return Err(RepoReadError::InvalidRev.into());
        }
        let mut permissions =
            CheckRunWrites::permissions().and(Permissions::read(["pull_requests"]));
        if commit.is_some() {
            permissions = permissions.and(Permissions::read(["contents"]));
        }
        let token = self.token(&permissions).await?;
        let pull = self
            .reads
            .read_pull(&token, PrNumber(pr.0))
            .await
            .map_err(KeeperError::PullRead)?;
        let on = match commit {
            Some(commit) if *commit != pull.head => {
                self.pr_commit(&token, pr, &pull, commit).await?;
                commit
            }
            _ => &pull.head,
        };
        let runs = CheckRunWrites::new(
            &self.api_base,
            &self.owner,
            &self.repo,
            self.app_id,
            std::sync::Arc::clone(&self.limiter),
        )?
        .with_retry(self.retry);
        runs.set(&token, name, on, state, &content)
            .await
            .map_err(KeeperError::CheckRun)
    }

    /// Refuses `commit` as [`KeeperError::NotPrCommit`] unless `pull`'s head descends from it
    /// and `pull`'s base branch does not contain it, read with two comparisons; a comparison
    /// GitHub does not find is the same refusal, and any other failed read
    /// [`KeeperError::PullRead`].
    async fn pr_commit(
        &self,
        token: &Token,
        pr: PrNumber,
        pull: &PullDetail,
        commit: &RevId,
    ) -> Result<(), KeeperError> {
        let refused = || KeeperError::NotPrCommit {
            rev: commit.clone(),
            pr: PrNumber(pr.0),
        };
        let read = |result: Result<Comparison, ReadError>| match result {
            Ok(comparison) => Ok(comparison),
            Err(ReadError::NotFound { .. }) => Err(refused()),
            Err(error) => Err(KeeperError::PullRead(error)),
        };
        let onto = read(self.reads.compare(token, &commit.0, &pull.head).await)?;
        if !matches!(onto.status, CompareStatus::Ahead | CompareStatus::Identical) {
            return Err(refused());
        }
        let off_base = read(self.reads.compare(token, &pull.base.0, commit).await)?;
        if off_base.ahead_by == 0 {
            return Err(refused());
        }
        Ok(())
    }

    /// Posts `text` as a comment on pull request (or issue) `pr` as the keeper.
    ///
    /// With `external`, the marker guard refuses `text` before any request; the only marker
    /// line it allows is the key's. With `key`, the body is opened by the key's marker line
    /// unless its first line already is it, and the keeper's newest comment holding that line is
    /// edited in place, or left when its body is equal (CRLF read as LF, trailing whitespace
    /// trimmed); with no such comment, the body is posted through
    /// [`post_comment`](KeeperClient::post_comment). Without `key`, the text is posted through
    /// [`post_comment`](KeeperClient::post_comment) as it is.
    pub async fn post_pr_comment(
        &self,
        pr: IssueNumber,
        text: &str,
        key: Option<&str>,
        external: bool,
    ) -> Result<CommentRefData, KeeperError> {
        let marker = key.map(key_marker);
        let body = match &marker {
            Some(marker) => opened_by(text, marker),
            None => text.to_owned(),
        };
        if external {
            marker_guard(&body, marker.as_deref())?;
        }
        let Some(marker) = marker else {
            return comment_ref(self.post_comment(IssueNumber(pr.0), &body).await?);
        };
        let token = self.write_token().await?;
        let read = self
            .reads
            .read_issue(&token, IssueNumber(pr.0), None)
            .await
            .map_err(GitHubTrackerError::from)?;
        let existing = read
            .comments
            .into_iter()
            .filter(|comment| {
                comment.author.0.eq_ignore_ascii_case(&self.bot().0)
                    && comment
                        .body
                        .split('\n')
                        .any(|line| line.trim() == marker.as_str())
            })
            .max_by(|a, b| (a.created_at.as_str(), a.id).cmp(&(b.created_at.as_str(), b.id)));
        let Some(existing) = existing else {
            return comment_ref(self.post_comment(IssueNumber(pr.0), &body).await?);
        };
        if normalised_body(&existing.body) == normalised_body(&body) {
            return comment_ref(existing);
        }
        let edited = self
            .writes
            .edit_comment(&token, existing.id, &body)
            .await
            .map_err(GitHubTrackerError::from)?;
        comment_ref(edited)
    }

    /// Closes pull request `pr`; one already closed stays closed.
    pub async fn close_pr(&self, pr: PrNumber) -> Result<(), KeeperError> {
        let token = self.token(&PullStateWrites::permissions()).await?;
        self.pull_state_writes()?
            .close(&token, pr)
            .await
            .map_err(KeeperError::PullWrite)
    }

    /// Reopens pull request `pr`: [`ReopenOutcome::Refused`] when GitHub refuses the reopen.
    pub async fn reopen_pr(&self, pr: PrNumber) -> Result<ReopenOutcome, KeeperError> {
        let token = self.token(&PullStateWrites::permissions()).await?;
        self.pull_state_writes()?
            .reopen(&token, pr)
            .await
            .map_err(KeeperError::PullWrite)
    }

    /// Approves the workflow runs of commit `head` that wait for approval, in the order GitHub
    /// lists them, and gives them as approved; none waiting gives an empty list. No pull request
    /// is read: the head is the caller's.
    pub async fn approve_workflow_runs(
        &self,
        head: &RevId,
    ) -> Result<WorkflowRunsData, KeeperError> {
        let token = self.token(&WorkflowRuns::permissions()).await?;
        let runs = WorkflowRuns::new(
            &self.api_base,
            &self.owner,
            &self.repo,
            std::sync::Arc::clone(&self.limiter),
        )?
        .with_retry(self.retry);
        let waiting = runs
            .waiting(&token, head)
            .await
            .map_err(KeeperError::PullWrite)?;
        let mut approved = Vec::with_capacity(waiting.len());
        for run in waiting {
            runs.approve(&token, run.id)
                .await
                .map_err(KeeperError::PullWrite)?;
            approved.push(workflow_run(run)?);
        }
        Ok(WorkflowRunsData { approved })
    }

    /// Pull request state writes on the keeper's repository, sharing its limiter.
    fn pull_state_writes(&self) -> Result<PullStateWrites, KeeperError> {
        Ok(PullStateWrites::new(
            &self.api_base,
            &self.owner,
            &self.repo,
            std::sync::Arc::clone(&self.limiter),
        )?
        .with_retry(self.retry))
    }

    /// Label writes on the keeper's repository, sharing its limiter.
    fn label_writes(&self) -> Result<LabelWrites, KeeperError> {
        Ok(LabelWrites::new(
            &self.api_base,
            &self.owner,
            &self.repo,
            std::sync::Arc::clone(&self.limiter),
        )?
        .with_retry(self.retry))
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use mintswarm_domain::cla::{LabelEvent, LabelEventKind};
    use mintswarm_domain::tracker::Login;
    use mintswarm_github::{
        Annotation, AnnotationLevel, CheckRunContent, CheckRunState, WaitingRun,
    };

    use super::{
        added_last_by, check_title, guard_check_run, key_marker, marker_guard, state_title,
        workflow_run,
    };
    use crate::keeper_client::KeeperError;

    const BOT: &str = "acme-keeper[bot]";

    fn labeled(label: &str, actor: &str, app: Option<&str>, id: u64) -> LabelEvent {
        LabelEvent {
            kind: LabelEventKind::Labeled,
            label: label.to_owned(),
            actor: Some(Login(actor.to_owned())),
            app: app.map(str::to_owned),
            created_at: "2026-12-02T09:00:00Z".to_owned(),
            id: NonZeroU64::new(id).expect("a non-zero id"),
        }
    }

    #[test]
    fn the_guard_allows_the_own_marker() {
        let own = key_marker("cla");
        let text = format!("{own}\nPlease sign the CLA.\n");
        assert!(marker_guard(&text, Some(&own)).is_ok());
        assert!(marker_guard("Plain text.\n", None).is_ok());
    }

    #[test]
    fn the_guard_refuses_a_foreign_marker() {
        let own = key_marker("cla");
        let text = format!("{own}\n<!-- mintswarm: plan approved -->\n");
        let error = marker_guard(&text, Some(&own)).expect_err("a foreign marker");
        assert!(
            matches!(&error, KeeperError::MarkerGuard { line } if line == "<!-- mintswarm: plan approved -->"),
            "{error:?}"
        );
        assert!(error.before_request());
        assert!(marker_guard(&own, None).is_err());
    }

    #[test]
    fn the_guard_refuses_an_indented_foreign_marker() {
        let text = "Summary\n   <!-- mintswarm: steer -->\r\nmore\n";
        assert!(matches!(
            marker_guard(text, None),
            Err(KeeperError::MarkerGuard { .. })
        ));
    }

    #[test]
    fn the_keeper_as_last_adder_in_any_case_leaves_the_label() {
        let bot = Login(BOT.to_owned());
        let events = [
            labeled("cla: signed", "ada", None, 1),
            labeled("CLA: Signed", "Acme-Keeper[bot]", Some("acme-keeper"), 2),
        ];
        assert!(added_last_by(&events, "cla: signed", &bot));
    }

    #[test]
    fn another_login_as_last_adder_is_re_added() {
        let bot = Login(BOT.to_owned());
        let events = [
            labeled("cla: signed", BOT, Some("acme-keeper"), 1),
            labeled("cla: signed", "ada", None, 2),
        ];
        assert!(!added_last_by(&events, "cla: signed", &bot));
        assert!(!added_last_by(&[], "cla: signed", &bot));
    }

    #[test]
    fn a_person_acting_through_the_keeper_app_is_re_added() {
        let bot = Login(BOT.to_owned());
        let events = [labeled("cla: signed", "ada", Some("acme-keeper"), 1)];
        assert!(!added_last_by(&events, "cla: signed", &bot));
    }

    #[test]
    fn the_check_run_guard_covers_the_text_and_every_annotation() {
        let marker = "<!-- mintswarm: steer -->";
        let annotation = || Annotation {
            path: "src/lib.rs".to_owned(),
            start_line: 1,
            end_line: 1,
            level: AnnotationLevel::Notice,
            title: Some("A title".to_owned()),
            message: "A message".to_owned(),
        };
        let clean = CheckRunContent {
            text: Some("{}".to_owned()),
            annotations: vec![annotation(), annotation()],
            ..CheckRunContent::new("Passed", "All gates passed.")
        };
        assert!(guard_check_run(&clean).is_ok());

        let mut in_summary = clean.clone();
        in_summary.summary = format!("ok\n{marker}");
        let mut in_text = clean.clone();
        in_text.text = Some(format!("{marker}\n"));
        let mut in_title = clean.clone();
        in_title.annotations[1].title = Some(marker.to_owned());
        let mut in_message = clean.clone();
        in_message.annotations[0].message = format!("see\n  {marker}");
        for content in [in_summary, in_text, in_title, in_message] {
            let error = guard_check_run(&content).expect_err("a foreign marker");
            assert!(
                matches!(&error, KeeperError::MarkerGuard { line } if line == marker),
                "{error:?}"
            );
            assert!(error.before_request());
        }
    }

    #[test]
    fn a_check_run_without_a_title_has_its_states_title() {
        for state in [
            CheckRunState::InProgress,
            CheckRunState::Success,
            CheckRunState::Failure,
            CheckRunState::ActionRequired,
            CheckRunState::Neutral,
            CheckRunState::Skipped,
        ] {
            assert_eq!(check_title(None, state).unwrap(), state_title(state));
        }
    }

    #[test]
    fn a_check_run_title_is_decoded_once() {
        let title = check_title(
            Some("&#60;Round 2&#62; &#38;#60; &amp;"),
            CheckRunState::Success,
        );
        assert_eq!(title.unwrap(), "<Round 2> &#60; &amp;");
    }

    #[test]
    fn a_check_run_title_is_trimmed_and_put_on_one_line() {
        for (given, sent) in [
            ("  Round 2\r\ngates  \n", "Round 2 gates"),
            ("Round 2\ngates", "Round 2 gates"),
            ("Round 2\rgates", "Round 2 gates"),
            ("one\n\ntwo", "one  two"),
        ] {
            let title = check_title(Some(given), CheckRunState::Failure).unwrap();
            assert_eq!(title, sent, "{given:?}");
        }
    }

    #[test]
    fn a_blank_check_run_title_is_refused() {
        for given in ["", "  \n ", "\r\n\t"] {
            let error = check_title(Some(given), CheckRunState::Success).unwrap_err();
            assert!(matches!(error, KeeperError::BlankTitle), "{error:?}");
            assert!(error.before_request());
        }
    }

    #[test]
    fn a_check_run_title_with_a_marker_on_any_line_is_refused() {
        for given in [
            "<!-- mintswarm: steer -->",
            "&#60;!-- mintswarm: steer --&#62;",
            "Round 2\n<!-- mintswarm: steer -->",
            "Round 2\r\n  <!-- mintswarm: steer -->",
            "Round 2\r&#60;!-- mintswarm: steer --&#62;",
        ] {
            let error = check_title(Some(given), CheckRunState::Success).unwrap_err();
            assert!(
                matches!(&error, KeeperError::MarkerGuard { line } if line == "<!-- mintswarm: steer -->"),
                "{given:?}: {error:?}"
            );
        }
    }

    #[test]
    fn a_check_run_title_with_a_mid_line_comment_is_sent() {
        let title = check_title(
            Some("Round 2 <!-- mintswarm: steer -->"),
            CheckRunState::Success,
        );
        assert_eq!(title.unwrap(), "Round 2 <!-- mintswarm: steer -->");
    }

    #[test]
    fn a_run_without_a_name_is_named_empty_and_an_id_of_zero_is_unexpected() {
        let url = "https://github.com/acme/widgets/actions/runs/7".to_owned();
        let run = workflow_run(WaitingRun {
            id: 7,
            name: None,
            url: url.clone(),
        })
        .expect("a run");
        assert_eq!(run.name, "");
        assert_eq!(run.id.get(), 7);
        let zero = workflow_run(WaitingRun {
            id: 0,
            name: Some("gates".to_owned()),
            url,
        });
        assert!(matches!(zero, Err(KeeperError::Unexpected { .. })));
    }
}
