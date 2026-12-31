---
name: msw-record-approval
description: "Follow up a plan, design or decomposition approval, changes request or rejection the plane recorded on the tracker: an approved plan's guarded implementing write. Use once per keeper decision record the plane-facts pass finds."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/record-approval.sh *)
---

# msw-record-approval

Run:

```
bash ${CLAUDE_SKILL_DIR}/record-approval.sh ISSUE SLUG RECORD_URL
```

The plane judges every approve, changes and reject command and label on the tracker, and posts the keeper's record, sets `msw-state`, releases the issue, records the decision's facts (the human `decision_taken`, its wait, for an approved decomposition the decomposed item root, and the `state_changed` facts) and, for a plan, writes the shadow line and the decision artefact. This skill posts nothing and records no fact: it runs once per record the plane-facts pass of the Session procedure (step 14) finds, for an approved plan's guarded `implementing` write and the attention removal.

RECORD_URL is the record's `#issuecomment-` URL on ISSUE. The script reads the comment and requires it to be by the keeper, on ISSUE, opening with a decision marker (`<!-- mintswarm: <kind> <ruling> -->` and the steer line), with its stable line and its `- Package:` line. The stable line, `<!-- mintswarm: decided {…} -->`, follows the steer line or the answer marker and gives the ruling, the approver, the time and the policy (`docs/architecture/approvals.md`, "Stable lines"); the sentence under it is not read. Only a record posted before records carried the line is read by its `**<Kind> <ruling>** by <approver> at <time>.` sentence. The ruling is `approved`, `changes_requested` or `rejected` (`changes requested` in the sentence). The script prints `record <URL> (<kind> <ruling> by <approver>)`. For an approved plan it reads `msw-state` (`msw-state.py get`) and, only while the value is still `plan approved`, the plane's target, sets the Pipeline state `Implementing` and `msw-state` `implementing`; once the value has moved on it writes nothing and says so, so a run on a record already handled is harmless. A line whose `policy` is `null` is a person's decision and is taken. An approval `msw-judged-plan` or `msw-judged-decomposition` posted itself, whose `policy` is `judged-80` or, without the line, whose sentence ends `under the maintainer's standing judged-80 policy.`, is skipped: the script prints `skipped:` and exits 0 with nothing written.

**Attention list:** once the script has taken the plane's record, whose release the plane made, call `mcp__mintswarm-session__attention_remove` with the issue's full URL (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`); removing an item no longer listed changes nothing. A skipped judged-80 record has no attention call here: the judged path never adds an item for a plan, and for a decomposition `msw-judged-decomposition` removes its own.

**Refusals:** `factory-branch`, `no-job-dir`, `not-a-record` (the comment is not a keeper decision record on ISSUE, its stable line does not read or disagrees with its marker, or the line has the policy `judged-80` on a rejection or any other policy). Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` is guarded by review and by the landing judge's safety verdict, without which the keeper lands none. A failed or interrupted run is resumed by invoking the skill again.
