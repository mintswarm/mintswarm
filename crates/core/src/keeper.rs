//! The keeper, design §8. [`checks`] decides whether a factory pull request may be merged, from
//! the facts the caller has read. [`pr`] holds the keeper's pull request operations, a PR
//! snapshot, labels with the re-add rule, a check run, keyed or external comments, closing and
//! reopening, and approving waiting workflow runs, and the marker guard that refuses a foreign
//! `<!-- mintswarm:` line in external text. [`review`] holds the review posting rule: one review
//! that comments or asks for changes, never approves, with line comments where the diff holds
//! the finding's position. [`land`] is the keeper's land operation: it reads a pull request's
//! facts, resolves the bot review threads [`threads`] finds answered, and squash-merges the pull
//! request at its approved head once every guard holds.
//!
//! [`judged`] is the keeper's one approving write path: when a landing decision record and the
//! pull request pass the judged landing policy of the base config, and every land guard but the
//! approval steer holds, it resolves the answered threads, posts the keeper's approving review
//! through [`ReviewApprovals`](mintswarm_domain::tracker::ReviewApprovals) and the approval
//! steer, then lands through [`land`]. [`review`] stays unable to approve.
//!
//! [`merge`] is the keeper's merge on the plane's reviews: it answers Approve comments with the
//! hint, and when [`checks::evaluate`] finds the pull request merge-ready, on the caller's facts
//! and again on a fresh read of each, posts the merge-ready record and squash-merges at the head
//! with a merge token minted for the one call; a refusal is answered once per head and reason
//! set. [`evaluate`] is the keeper's evaluation of one pull request on its `evaluate` job: it
//! reads the pull request once and, for a pipeline pull request, the facts through
//! [`merge::read`], asks for dismissed approvals again through [`rerequest`], and then runs
//! [`merge`] with a merge token the tracker mints itself. [`rerequest`] also runs for a pipeline
//! pull request whose branch names no issue, which is then skipped. [`merge_facts`] turns what a
//! merge at the recorded head landed into the plane facts of the linked issue: `pr_merged`, the
//! landing decision with its human wait, and the merged root.
//!
//! [`rerequest`] is the keeper's repeated review request: on an open, non-draft pipeline pull
//! request, a person with write access whose approval was dismissed is asked to review again, once
//! for each dismissal, with a comment that says why.
//!
//! [`pipeline_pull`] is the one rule for a pipeline pull request, a `mintswarm/` head by the
//! bee, until the engine derives them (#1616). [`skipped`] is the keeper's skipped poster: on
//! the evaluation's read, a pull request into the work branch that is not a pipeline pull request
//! gets `mintswarm/landing` at `skipped` on its head, unless a keeper App's run of it is there.
//! [`landing_success`] is the keeper's success post: the shared squash of [`merge`] and [`land`]
//! sets a pipeline pull request's `mintswarm/landing` to `success` right before the merge call,
//! unless the keeper's own run is already `success`, and sets it back when the merge lands
//! nothing.
//!
//! [`shape`] is the approved shape's push-time record: each pushed head of a job branch, its
//! previous head and whether it kept that head's shape, and the chain of kept heads back from a
//! pull request's head that [`evaluate`] passes to the checks as `same_shape`.
//!
//! [`close_issue`] is the keeper's issue close: on a keeper steer that records the decision, it
//! closes an open work issue as completed when a merged pull request delivered it, or as not
//! planned when another issue replaced it, with a keyed note citing both.
//!
//! [`release_tag`] is the keeper's release tag: on a keeper steer that records the maintainer's
//! request, it creates the annotated release tag on a commit of the work branch whose workspace
//! version the tag names, refusing a tag that exists, and posts a keyed note citing the record,
//! the tag object and the commit.

pub mod checks;
pub mod close_issue;
pub mod evaluate;
pub mod judged;
pub mod land;
pub mod landing_success;
pub mod merge;
pub mod merge_facts;
pub mod pipeline_pull;
pub mod pr;
pub mod release_tag;
pub mod rerequest;
pub mod review;
pub mod shape;
pub mod skipped;
pub mod threads;
