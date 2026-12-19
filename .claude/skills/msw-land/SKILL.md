---
name: msw-land
description: "Close out a mintswarm job's PR the plane's keeper merged (its facts, the job and its head branch), or with --glossary land a green glossary PR through the keeper's land operation (`mintswarm-server tool land --glossary`)."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/land.sh *)
---

# msw-land

Run:

```
bash ${CLAUDE_SKILL_DIR}/land.sh PR | --glossary PR
```

The plane's keeper merges job PRs on the maintainer's approving review. `land.sh PR` closes out a PR it merged, once per merged PR the plane-facts pass of the Session procedure (step 14) finds. It takes only a `mintswarm/<issue>-<slug>` head and fails on any other, a glossary head included; it refuses `pr-not-merged` unless the PR is merged and carries a keeper merge-ready record (`<!-- mintswarm: merge ready -->`) whose `Head:` line names its head. It then runs `finish.sh` for the job its head branch names (Session procedure, steps 6 and 13): the PR released, each review job of the job (the worktree `mintswarm-<issue>-<slug>-<kind>-review` of an artefact review, step 23) archived to `build/job-archive/<issue>/<kind>-review/` with its worktree and branch removed (a failed copy keeps that worktree and fails), the job directory archived to `build/job-archive/<issue>/` (and `$MSW_JOB_BACKUP <worktree>` run when it is set), the worktree and branch removed, the main checkout fast-forwarded when it is on the work branch, and the Pipeline state `Done`; the plane sets the `done` state when the issue closes.

**Head branch:** last, it reads `git/ref/heads/<branch>` through `bot-gh.sh api` once and, while the branch is still there, up to five more times 2 s apart: a 404 is deleted, a ref that answers is kept at its sha, and any other failure is unknown. It prints `head_branch: deleted`, `head_branch: kept at <sha>` or `head_branch: unknown (<reason>)`, and deletes a kept or unknown branch as the bee (`bot-gh.sh api --method DELETE …/git/refs/heads/<branch>`). A DELETE answered 422 "Reference does not exist", or a ref that reads 404 after the DELETE, is deleted; any other failure is printed with the PR's link and refuses `branch-not-deleted` after the last write and fact.

**Facts:** before `finish.sh`, `pr_merged` at the PR's `mergedAt` and, for a PR that closes its issue (`closingIssuesReferences`), the item root, through `msw_merged_facts` (common.sh); then the latest `APPROVED` review, read through REST, as the landing's `decision_taken` (`tool fact decision --kind landing_approval --actor-kind human`, the review's URL, `submitted_at` and author). A fact that was not recorded still lets `finish.sh` run. Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

`land.sh --glossary PR` runs `mintswarm-server tool land --glossary` with no steer (step 18), whose merge guard 5 refuses a pending, failing or missing check (keeper checks outside `tracker.actions.merge.required_checks` skipped) and makes the script fail with exit 2; on a merge it acts on that tool's own `head_branch:` line the same way, without reading the branch again. Proposing a glossary PR stays the documented `tool glossary propose` command.

**Attention list:** once the PR has landed and `finish.sh` has released it, call `mcp__mintswarm-session__attention_remove` with the PR's full URL (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).

**Refusals:** `factory-branch`, `pr-not-merged`, `no-job-dir`, `branch-not-deleted`, `fact-not-recorded`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` is guarded by review and by the landing judge's safety verdict, without which the keeper lands none. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `finish.sh`, which msw-judged-land calls too.
