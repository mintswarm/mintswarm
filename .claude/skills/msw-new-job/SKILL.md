---
name: msw-new-job
description: "Start a mintswarm job for an issue: its worktree and branch, inputs, Pipeline state, state and ancestor decisions. Use when the session picks up an unblocked issue, with --refresh to rebuild inputs/issue.md after a Q&A record or steer, or with --review to make the review job of an artefact review round."
allowed-tools: Bash(bash .claude/skills/msw-new-job/new-job.sh *)
---

# msw-new-job

Run:

```
bash .claude/skills/msw-new-job/new-job.sh ISSUE SLUG KIND | --refresh ISSUE SLUG | --review ISSUE SLUG KIND ROUND
```

Checks first, before it creates anything, that the issue is eligible: it carries a trusted label (`tracker.ingest.trusted.labels`) that a trusted actor set, a person in `tracker.ingest.trusted.authors` or one of mintswarm's own Apps, whoever wrote the issue. It also checks that the issue's title and body, and its parent's, are accepted: every edit made since a trusted actor set the label, or since a trusted actor wrote a parent that carries no such label, is a trusted actor's ([Intake trust](../../../docs/architecture/project-trackers.md#intake-trust), "The text"). It mints a bee token with `issues: read` for that and runs `tool intake-trust` with `--issue-text` and `--parent-text` on the config at `origin/<work branch>`, and writes `inputs/issue.md` and the parent's issue from the text the tool judged, never from a read of its own. `--refresh` makes the same check of the issue, by the config at `origin/<work branch>` too, before it rewrites `inputs/issue.md`. `--review` copies the author job's `issue.md`, which was checked, and the parent's text is judged by the ancestor decisions.

Then creates the worktree `.mintswarm/worktrees/mintswarm-<issue>-<slug>` of the main checkout on the branch `mintswarm/<issue>-<slug>` from `origin/<work branch>`, writes the holder record `.mintswarm/job/holder.json` (the holding session's id, `CLAUDE_CODE_HOST_SESSION_ID` when set, else `CLAUDE_CODE_SESSION_ID`, with the repository, issue and branch, which the session plugin reads for the session's watch set; it goes with the worktree, and with no session id none is written), writes `inputs/issue.md` (the header with the Kind and Components, the body, the steer comments that count as "Maintainer decisions" and the note comments that count as "Runner notes"), copies the parent's issue and artefacts, writes `inputs/vcs.json`, publishes the `Pipeline state` artefact, sets `analysing` with `tool field` and runs `tool ancestor-decisions fetch` and `assemble` (Session procedure, steps 5, 12 and 17 of `.mintswarm/dogfood/github/README.md`).

**Whose comments count.** A steer or a note reaches a job's inputs only when its comment opens with the marker and one of these wrote it: the keeper, the bee, or a person with write access. A steer by the bee counts only before the cut-over; a note by the bee counts at any time. An App is known by its account type and its whole login, a person by account type and write access. `marked_comments` in `new-job.sh` is the one place that holds this rule, for steers and notes alike. Each note left out is named on stderr by its author's login and its link, never by its text; `inputs/issue.md` does not mention it. A permission answered with 404 means no access; any other failed read of the comments or of a permission exits 2.

**Other readers of the note marker.** None of them hands a note's text to a job, so none needs the rule; a new reader that does applies it.

- `new-job.sh --review` copies the author job's `issue.md` and reads no comment.
- `latest_key` in `crates/core/src/state_sync/report.rs` takes only notes by the plane's own login, to avoid posting one twice.
- The closing-note lookup in `crates/core/src/keeper/close_issue.rs` takes only a note by the keeper with the same body.
- `note_key` and `comment_key` in `crates/core/src/tracker/github.rs` take the key line of a body their caller already chose: one about to be posted, or a note `latest_key` found by its author.
- `crates/github/src/comments.rs`: the probe for an earlier post takes only comments by the client's own login; the other checks read a body about to be posted.
- `comment_mark` in `crates/github/src/reads.rs` takes a note only from the configured bot, and only tests call it.

`--refresh ISSUE SLUG` rebuilds `inputs/issue.md` only, keeping its kind, once the issue passes the check; on a refusal or a failure `inputs/issue.md` stays as it was. Run it after each Q&A record, before the next stage.

`--review ISSUE SLUG KIND ROUND` makes or refreshes the review job of the author job `ISSUE SLUG` for round ROUND of an artefact review (Session procedure, step 23); KIND is `plan`, `design` or `decomposition`. When the worktree `.mintswarm/worktrees/mintswarm-<issue>-<slug>-<kind>-review` is missing, it adds it on the branch `mintswarm/<issue>-<slug>-<kind>-review` at the base in the author job's `inputs/vcs.json`, never at `origin/<work branch>`, and writes the holder record. Every run copies the author job's `inputs/issue.md` and `inputs/vcs.json`, runs the ancestor decisions (step 17), updates the issue's existing Pipeline state to `<Kind> review round <ROUND>`, and sets `planning` (plan, decomposition) or `designing` (design). It never publishes a new Pipeline state, sets `analysing` or copies parent artefacts. A bad KIND or ROUND exits 2.

**Refusals:** `job-exists` (the worktree is there already; never for `--review`, which runs every round), `issue-not-eligible` (the issue has no trusted label, or no trusted actor set it; the message says which, and nothing was created or rewritten), `issue-text-not-accepted` (someone who is not a trusted actor edited the title or body of the issue or of its parent since the label was set, GitHub does not show an event after the parent was created, or no trusted actor took in or wrote the parent; for an edit the message names the issue, the editor and the time, for an event GitHub does not show the issue and the remedy, and nothing was created or rewritten; from `--review`, `tool ancestor-decisions assemble` refuses it for the parent before the Pipeline state is touched), `no-job-dir` (`--refresh` without a job, or `--review` without the author job). Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr, a trust check that gave no answer included.

After `issue-not-eligible`, a trusted actor sets the trusted label; a label that is already there must be removed and set again, since only its latest setter counts. After `issue-text-not-accepted`, a trusted actor reads the text as it stands, then removes the trusted label and sets it again, or sets one on a parent that has none, to take the text in. Tell the maintainer, and never set the label to get past either refusal.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted `--refresh` or `--review` is run again, and so is a new job that failed before its worktree was made. After that, a new job refuses `job-exists`, so the worktree and its branch `mintswarm/<issue>-<slug>` are removed first.

This skill's directory owns `common.sh`, which every session skill script sources, and `pipeline-state.py`, the Pipeline state text; the other skills call them here.
