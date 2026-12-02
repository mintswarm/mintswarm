---
name: msw-land
description: "Land a mintswarm job's PR the maintainer approved on GitHub, or with --glossary a green glossary PR, through land.py as the keeper, then close the job out."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/land.sh *)
---

# msw-land

Run:

```
bash ${CLAUDE_SKILL_DIR}/land.sh PR | --glossary PR
```

`land.sh PR` requires the PR to be `APPROVED` and `CLEAN` and not a draft, posts the keeper's approval steer quoting the review time, runs `land.py --sha <head> --base origin/<work branch>`, then `finish.sh` for the job its head branch names (Session procedure, steps 6 and 13): the PR released, the job directory archived to `build/job-archive/<issue>/` (and `$MSW_JOB_BACKUP <worktree>` run when it is set), the worktree and branch removed, the main checkout fast-forwarded when it is on the work branch, and the Pipeline state and state `done`.

`land.sh --glossary PR` requires green checks and runs `land.py --glossary` with no steer (step 18). Proposing a glossary PR stays the documented `tool glossary propose` command.

**Refusals:** `factory-branch`, `pr-not-approved`, `checks-not-green`, `no-job-dir`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` stays with the maintainer through review. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `finish.sh` and `resolve-threads.sh`, which msw-judged-land calls too.
