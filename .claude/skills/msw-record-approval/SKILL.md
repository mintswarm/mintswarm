---
name: msw-record-approval
description: "Record the facts of a plan, design or decomposition approval or rejection the plane recorded on the tracker. Use once per keeper decision record the plane-facts pass finds."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/record-approval.sh *)
---

# msw-record-approval

Run:

```
bash ${CLAUDE_SKILL_DIR}/record-approval.sh ISSUE SLUG RECORD_URL
```

The plane judges every approval command and label on the tracker, and posts the keeper's approval or rejection record, sets `msw-state`, releases the issue and, for a plan, writes the shadow line and the decision artefact. This skill posts nothing: it records the facts the plane leaves to the session, once per record the plane-facts pass of the Session procedure (step 14) finds.

RECORD_URL is the record's `#issuecomment-` URL on ISSUE. The script reads the comment and requires it to be by the keeper, on ISSUE, opening with a decision marker (`<!-- mintswarm: <kind> <ruling> -->` and the steer line), with its stable line and its `- Package:` line. The stable line, `<!-- mintswarm: decided {…} -->`, follows the steer line or the answer marker and gives the ruling, the approver, the time and the policy (`docs/architecture/approvals.md`, "Stable lines"); the sentence under it is not read. Only a record posted before records carried the line is read by its `**<Kind> <ruling>** by <approver> at <time>.` sentence. From it, it records the human `decision_taken` (`tool fact decision --kind <kind>_approval --actor-kind human --verdict approved|rejected`) with the package as `--request-url`: for a record that answers a command (`<!-- mintswarm: answer ID -->`), the command comment's URL and `created_at`; for a record with no answer marker (a `plan approved` label), the record's own URL and `created_at`. For an approved decomposition it also records the item root, `tool fact --worktree <main checkout> root --outcome decomposed --end <time>`. For an approved plan it first sets the Pipeline state `Implementing` and `msw-state` `implementing`. A line whose `policy` is `null` is a person's decision, approved or rejected, and is recorded. An approval `msw-judged-plan` or `msw-judged-decomposition` posted itself, whose `policy` is `judged-80` or, without the line, whose sentence ends `under the maintainer's standing judged-80 policy.`, is skipped: the script prints `skipped:` and exits 0 with nothing recorded, since that skill recorded its facts. Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

**Attention list:** once the script has recorded the plane's record, whose release the plane made, call `mcp__mintswarm-session__attention_remove` with the issue's full URL (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`); a skipped judged-80 record has no attention call here: the judged path never adds an item for a plan, and for a decomposition `msw-judged-decomposition` removes its own.

**Refusals:** `factory-branch`, `no-job-dir`, `not-a-record` (the comment is not a keeper decision record on ISSUE, its stable line does not read or disagrees with its marker, or the line has the policy `judged-80` on a rejection or any other policy), and `fact-not-recorded`, last. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` is guarded by review and by the landing judge's safety verdict, without which the keeper lands none. A failed or interrupted run is resumed by invoking the skill again.
