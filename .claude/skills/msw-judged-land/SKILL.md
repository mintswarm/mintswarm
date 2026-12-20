---
name: msw-judged-land
description: "Land a mintswarm job's PR under the judged landing policy of the base config, through mintswarm-server tool land --judged, only when the landing record and the PR pass its fail-closed checks; otherwise it refuses and the PR waits for the maintainer."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/judged-land.sh *)
---

# msw-judged-land

Run:

```
bash ${CLAUDE_SKILL_DIR}/judged-land.sh ISSUE SLUG
```

First, offline, before any tracker call, it reads the landing decision record's binding line that msw-landing-post keeps in `outputs/landing-record.binding` and takes the record's artefact number from it. Then it fetches and runs `mintswarm-server tool land --judged <number> --issue <issue>` through `msw_land` at the head of `origin/mintswarm/<issue>-<slug>`, with the job's address and review artefact numbers. The keeper's judged approval reads its policy from `.mintswarm/config.yaml` at the work branch: the threshold of `approval.landing`, and the waived hard triggers and protected paths of `pipeline.landing`. Before any write it checks the record (its tool and version, bound to this PR at this head, a usable floor with no hit but one of `steers` that the steer verdicts settle, a `followed` steer verdict on each steer of the record and no other steer verdict, confidence at the threshold, no unwaived hard trigger, no unsafe safety verdict, and a safe one on each waived hard trigger it lists) and the PR (a non-empty changed-file list, renames counted on both sides, whose every protected path has a safe safety verdict in the record; every guard of the keeper's land operation but the approval steer: green gates check runs, suites and statuses, and no unanswered thread).

**Live steers:** in these checks, in the guards after its approval and once more right before the merge, the keeper compares the recorded steers with the live ones. It refuses a steer on the PR, of any age, that is not in the record with the same text, its own approval steer of the head aside; such a steer made or edited on the issue at or after the plan's approval; and, whatever the verdict says, a reject command, a rejection record or a review that still requests changes. A person's inline comment opens a thread that only a person resolves, and an open thread stops the landing even when its steer is followed.

**Experimental exemption:** for a PR whose every changed path, on both sides of a rename, lies in a folder of `pipeline.experimental_folders` at the work branch, the judgement is ignored, an unusable one included, and so is every floor rule but `checks`, `review`, `steers` and `review-requests`, each of which must have been evaluated. A protected path keeps its safety verdict: without a safe one the PR is refused, and the judgement's other safety verdicts do not count. The steer verdicts count as for any other PR: each recorded steer needs a `followed` one from a usable judgement. Everything else above still counts, and the review and the approval steer name the exemption as their ground.

Only then does it resolve the threads an address round fixed or a later passing review round accepted, post the keeper's APPROVE review and approval steer citing the landing record, and land the PR through the keeper's land operation. The script then closes the job out with `finish.sh` (Session procedure, steps 6 and 13).

**Facts:** once `tool land` merged, `msw_land` records `pr_merged` at its `merged_at` and, when it prints `closes: #<issue>`, the item root; a fact that was not recorded still lets `finish.sh` run. Last, the keeper's APPROVE review is the landing's `decision_taken` (`tool fact decision --kind landing_approval --actor-kind delegated`, the review's URL, time and login from the subcommand's `approved:`, `approved_at:` and `approved_by:` lines), recorded also when the review was posted but the merge then refused. Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

**Attention list:** once the PR has landed and `finish.sh` has released it, call `mcp__mintswarm-session__attention_remove` with the PR's full URL (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).

**Refusals:** `factory-branch`, `no-job-dir`, `no-landing-record` (checked offline before any tracker call: `outputs/landing-record.binding` is missing or holds no artefact number), `pr-not-found`, and `fact-not-recorded`, last. Each prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. When `tool land --judged` does not land the PR, its `refused:` lines (each reason of the judged approval or the land operation) pass through on stderr and the script exits with the subcommand's code: 1 for a refusal or a failure reaching GitHub, 2 for a usage or config refusal, such as a base config that gives no judged landing policy. Exit 2 is also any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` is guarded by review and by the landing judge's safety verdict, without which the keeper lands none. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `preconditions.py`, the fail-closed checks the judged plan and decomposition skills run, with the plan and decomposition paths' threshold and waived triggers, and the `experimental` subcommand `landing-pre.sh` runs to hold a diff to its plan's experimental exemption, and `selftest.py`, the `session-skills-selftest` gate.
