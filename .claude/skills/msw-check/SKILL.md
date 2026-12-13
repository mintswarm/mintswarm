---
name: msw-check
description: "Post the keeper check a mintswarm review or address round shows while it runs: mintswarm/review or mintswarm/address at in_progress. Use right before dispatching the review or address stage."
allowed-tools: Bash(bash .claude/skills/msw-check/check.sh *)
---

# msw-check

Run, right before dispatching the review stage of round ROUND:

```
bash .claude/skills/msw-check/check.sh ISSUE SLUG review ROUND
```

and right before dispatching the address stage of round ROUND:

```
bash .claude/skills/msw-check/check.sh ISSUE SLUG address ROUND
```

`review` sets the keeper check `mintswarm/review` to `in_progress` on the job worktree's `HEAD`, the commit under review, titled `Round ROUND of CAP: under review` (`pipeline.review.max_rounds` at the work branch). `msw-post-review` posts its conclusion.

`address` sets `mintswarm/address` to `in_progress` on the commit the review judged, the head of kept round `review-ROUND`, titled `Round ROUND: addressing the review`. It posts only for a round that answers a kept bee review round: the job's `.mintswarm/job/address-due`, which `msw-post-review` writes when it keeps a round without `--no-address`, holds ROUND, and the newest kept round is `review-ROUND` and holds `review.md`. A gate-fix, human-review or rebase round prints `no address check: <reason>` and posts nothing. `msw-address` posts its conclusion.

Both post through `msw_check_run` of `msw-new-job/common.sh`, with the title rendered from `.mintswarm/pipelines/templates/checks/` and the external id `mintswarm-ISSUE-SLUG/review-ROUND` or `…/address-ROUND`. A post that fails prints `check not posted: …` on stderr and the script still exits 0: the round goes on.

**Refusals:** `no-job-dir`, `pr-not-found`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location.
