---
name: msw-new-job
description: "Start a mintswarm job for an issue: its worktree and branch, inputs, Pipeline state, state and ancestor decisions. Use when the session picks up an unblocked issue, or with --refresh to rebuild inputs/issue.md after a Q&A record or steer."
allowed-tools: Bash(bash .claude/skills/msw-new-job/new-job.sh *)
---

# msw-new-job

Run:

```
bash .claude/skills/msw-new-job/new-job.sh ISSUE SLUG KIND | --refresh ISSUE SLUG
```

Creates the worktree `.mintswarm/worktrees/mintswarm-<issue>-<slug>` of the main checkout on the branch `mintswarm/<issue>-<slug>` from `origin/<work branch>`, writes the holder record `.mintswarm/job/holder.json` (the holding session's id, `CLAUDE_CODE_HOST_SESSION_ID` when set, else `CLAUDE_CODE_SESSION_ID`, with the repository, issue and branch, which the session plugin reads for the session's watch set; it goes with the worktree, and with no session id none is written), writes `inputs/issue.md` (the header with the Kind and Components, the body, the steer comments that count (the keeper's, the bee's before the cut-over, and those of persons with write access) as "Maintainer decisions" and the note comments as "Runner notes"), copies the parent's issue and artefacts, writes `inputs/vcs.json`, publishes the `Pipeline state` artefact, sets `analysing` with `tool field` and runs `tool ancestor-decisions fetch` and `assemble` (Session procedure, steps 5, 12 and 17 of `.mintswarm/dogfood/github/README.md`).

`--refresh ISSUE SLUG` rebuilds `inputs/issue.md` only, keeping its kind; run it after each Q&A record, before the next stage.

**Refusals:** `job-exists` (the worktree is there already), `no-job-dir` (`--refresh` without a job). Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `common.sh`, which every session skill script sources, and `pipeline-state.py`, the Pipeline state text; the other skills call them here.
