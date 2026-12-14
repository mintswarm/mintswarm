---
name: msw-commit
description: "Commit named files in a mintswarm job's worktree as the bee with tool commit, such as stage work the permission classifier refused to commit, or conclude a merge of the work branch."
allowed-tools: Bash(bash .claude/skills/msw-commit/commit.sh *)
---

# msw-commit

Run:

```
bash .claude/skills/msw-commit/commit.sh ISSUE SLUG [-m MSG]... -- PATHS...
```

Runs `tool commit` in the job's worktree, which formats the staged paths with the configured formatters and commits them as the bee (Session procedure, step 15). It reads the project setup at `origin/<work branch>`, never the job's own copy, so a job that adds a setup key still commits. Stage conflict resolutions by name and leave out `-m` to conclude a merge with git's message.

**Refusals:** `no-job-dir`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.
