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

Checks first, before it creates anything, that the issue is eligible: it carries a trusted label (`tracker.ingest.trusted.labels`) that a trusted actor set, a person in `tracker.ingest.trusted.authors` or one of mintswarm's own Apps, whoever wrote the issue. It mints a bee token with `issues: read` for that and runs `tool intake-trust` on the config at `origin/<work branch>`. `--refresh` and `--review` work on a job that exists, so they do not check.

Then creates the worktree `.mintswarm/worktrees/mintswarm-<issue>-<slug>` of the main checkout on the branch `mintswarm/<issue>-<slug>` from `origin/<work branch>`, writes the holder record `.mintswarm/job/holder.json` (the holding session's id, `CLAUDE_CODE_HOST_SESSION_ID` when set, else `CLAUDE_CODE_SESSION_ID`, with the repository, issue and branch, which the session plugin reads for the session's watch set; it goes with the worktree, and with no session id none is written), writes `inputs/issue.md` (the header with the Kind and Components, the body, the steer comments that count (the keeper's, the bee's before the cut-over, and those of persons with write access) as "Maintainer decisions" and the note comments as "Runner notes"), copies the parent's issue and artefacts, writes `inputs/vcs.json`, publishes the `Pipeline state` artefact, sets `analysing` with `tool field` and runs `tool ancestor-decisions fetch` and `assemble` (Session procedure, steps 5, 12 and 17 of `.mintswarm/dogfood/github/README.md`).

`--refresh ISSUE SLUG` rebuilds `inputs/issue.md` only, keeping its kind; run it after each Q&A record, before the next stage.

`--review ISSUE SLUG KIND ROUND` makes or refreshes the review job of the author job `ISSUE SLUG` for round ROUND of an artefact review (Session procedure, step 23); KIND is `plan`, `design` or `decomposition`. When the worktree `.mintswarm/worktrees/mintswarm-<issue>-<slug>-<kind>-review` is missing, it adds it on the branch `mintswarm/<issue>-<slug>-<kind>-review` at the base in the author job's `inputs/vcs.json`, never at `origin/<work branch>`, and writes the holder record. Every run copies the author job's `inputs/issue.md` and `inputs/vcs.json`, runs the ancestor decisions (step 17), updates the issue's existing Pipeline state to `<Kind> review round <ROUND>`, and sets `planning` (plan, decomposition) or `designing` (design). It never publishes a new Pipeline state, sets `analysing` or copies parent artefacts. A bad KIND or ROUND exits 2.

**Refusals:** `job-exists` (the worktree is there already; never for `--review`, which runs every round), `issue-not-eligible` (the issue has no trusted label, or no trusted actor set it; the message says which, and nothing was created), `no-job-dir` (`--refresh` without a job, or `--review` without the author job). Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr, a trust check that gave no answer included.

After `issue-not-eligible`, a trusted actor sets the trusted label; a label that is already there must be removed and set again, since only its latest setter counts. Tell the maintainer, and never set the label to get past the refusal.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `common.sh`, which every session skill script sources, and `pipeline-state.py`, the Pipeline state text; the other skills call them here.
