---
name: msw-land
description: "Land a mintswarm job's PR the maintainer approved on GitHub, or with --glossary a green glossary PR, through the keeper's land operation (`mintswarm-server tool land`), then close the job out."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/land.sh *)
---

# msw-land

Run:

```
bash ${CLAUDE_SKILL_DIR}/land.sh PR | --glossary PR
```

`land.sh PR` requires the PR to be `APPROVED`, `CLEAN` or `BLOCKED` (the land operation resolves the answered threads that keep it blocked, and checks mergeability, checks and threads itself), and not a draft, posts the keeper's approval steer quoting the review time, runs `mintswarm-server tool land --sha <head> --base origin/<work branch> --issue <issue>` through `msw_land` (common.sh) with the job's address and review artefact numbers from `.mintswarm/job/address-bindings` and `review-bindings`, then `finish.sh` for the job its head branch names (Session procedure, steps 6 and 13): the PR released, the job directory archived to `build/job-archive/<issue>/` (and `$MSW_JOB_BACKUP <worktree>` run when it is set), the worktree and branch removed, the main checkout fast-forwarded when it is on the work branch, and the Pipeline state `Done`; the plane sets the `done` state when the issue closes.

**Facts:** once `tool land` merged, `msw_land` records `pr_merged` at the `merged_at` it prints and, for a `Closes #N` PR (`closes: #N`), the item root; a fact that was not recorded still lets `finish.sh` run. Last, the latest `APPROVED` review, read through REST, is the landing's `decision_taken` (`tool fact decision --kind landing_approval --actor-kind human`, the review's URL, `submitted_at` and author). Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

`land.sh --glossary PR` requires green checks and runs `mintswarm-server tool land --glossary` with no steer (step 18). Proposing a glossary PR stays the documented `tool glossary propose` command.

**Attention list:** once the PR has landed and `finish.sh` has released it, call `mcp__mintswarm-session__attention_remove` with the PR's full URL (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).

**Refusals:** `factory-branch`, `pr-not-approved`, `checks-not-green`, `no-job-dir`, `fact-not-recorded`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` stays with the maintainer through review. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `finish.sh`, which msw-judged-land calls too.
