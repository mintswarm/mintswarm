---
name: msw-pr-ready
description: "Mark a mintswarm job's PR ready for review: post the approval package, mark ready, request review from the code owners, assign them and update the Pipeline state and state."
allowed-tools: Bash(bash .claude/skills/msw-pr-ready/pr-ready.sh *)
---

# msw-pr-ready

Run:

```
bash .claude/skills/msw-pr-ready/pr-ready.sh ISSUE SLUG PACKAGE_FILE
```

Posts PACKAGE_FILE on the PR (Session procedure, step 4: the modes and the full URLs), marks the PR ready, runs `mintswarm-server request-review` (as the keeper, through `runner-at-base.sh`) and `assign-approvers.py assign … pr` at the job base, writes the Pipeline state `Awaiting approval, PR #N` and sets `awaiting merge`.

**Keeper check:** after the assignment, `mintswarm/landing` is set on the landing head, with `msw_landing_verdict` of `msw-new-job/common.sh`, from the judged landing's dry run (`mintswarm-server tool land --judged N --dry-run`, N from `outputs/landing-record.binding`, writing nothing): `success` when it passes, the auto-approval band, and `action_required` otherwise, when the PR goes to the maintainer, with the landing artefact of `outputs/landing-artefact.binding` as the details URL and `landing.json` as the text. This is the first landing pass's verdict: the PR was a draft when msw-landing-post ran, and msw-landing-post posts the verdict of a later pass itself. After a floor hit, which msw-landing-post posted, or without the landing record, it prints `no landing verdict check: …`. A post that fails prints `check not posted: …` and the skill goes on.

**Facts:** last, it records the package as the landing's `decision_requested` (`tool fact request --kind landing_approval --stage landing --stage review --stage address`, the package comment's URL and GitHub's `created_at`). Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

**Partial review request:** when `mintswarm-server request-review` exits 3, the other code owners were requested, but an approval group's own code owners could not be asked, as when its only owner opened the PR or has no write access; its note on stderr names the group. The script goes on, writes `review requested in part` in the Pipeline state, assigns, records the fact and, after its last write, refuses `review-partial`: the tracker writes stand, and the skill is not run again for it. Report the noted group to the maintainer. The attention list entry below is still added. Any other failure of the request stops the script there, before the assignment.

**Attention list:** once the script has assigned the code owners, call `mcp__mintswarm-session__attention_add` with the PR's full URL and `PR approval` (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).

**Refusals:** `pr-not-found`, `no-job-dir`, `review-partial`, `fact-not-recorded`; `review-partial` is the refusal when both apply, with the `fact not recorded: …` line on stderr too. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.
