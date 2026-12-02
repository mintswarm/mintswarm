---
name: msw-record-approval
description: "Record a maintainer's approval of a mintswarm plan, design or decomposition given on the tracker, only when the approving comment or hand-set state checks out. Use on a plan, design or decomposition approve comment, or a hand-set line from watch-plan-approvals.py."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/record-approval.sh *)
---

# msw-record-approval

Run:

```
bash ${CLAUDE_SKILL_DIR}/record-approval.sh ISSUE SLUG COMMENT_URL|--hand-set BAND [plan|design|decomposition]
```

For a plan, a design or a decomposition approved by comment, `preconditions.py approval` requires the cited comment to be by the issue's owner with write, maintain or admin permission, not a bot, unedited, posted after the latest package, with `approve` (any case) as its first line, or for a plan also `/approve-plan`, and the package digest to be that of `outputs/<kind>.md`. For a plan set by hand (`--hand-set`), it requires the `hand-set #N …` line `watch-plan-approvals.py` prints for the issue at the job base, with the package digest equal to the sha256 of `outputs/plan.md`. Only then does it post the keeper's approval record (Session procedure, step 14 layout, with the `approve-plan` marker for a plan comment), append the `maintainer` object to `outputs/decision.json`, republish `Plan approval decision` and update the shadow record (plans), release the issue and, for a plan, set `plan approved`, then `implementing`. BAND is the assessed band, quoted in the record. A decomposition's children are filed separately.

**Refusals:** `factory-branch`, `no-job-dir`, `digest-mismatch`, and the codes of `preconditions.py approval`: `watcher-failed` and `no-approval-line` (`--hand-set` only), `approver-not-owner`, `approver-bot`, `approver-no-write`, `comment-edited`, `comment-before-package`, `not-approve`, `unreadable-input`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` stays with the maintainer through review. A failed or interrupted run is resumed by invoking the skill again.
