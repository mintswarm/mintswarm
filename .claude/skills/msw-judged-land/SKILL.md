---
name: msw-judged-land
description: "Land a mintswarm job's PR under the maintainer's standing judged-80 policy, only when the landing record and the PR pass their fail-closed checks; otherwise it refuses and the PR waits for the maintainer."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/judged-land.sh *)
---

# msw-judged-land

Run:

```
bash ${CLAUDE_SKILL_DIR}/judged-land.sh ISSUE SLUG
```

First, offline, `preconditions.py landing --record-only` on `outputs/landing.json`: a usable floor whose hits are only `require-human-paths` or `require-human-components`, confidence of at least 80 and no hard trigger but `credentials`. Still offline, before any tracker call, it reads the landing decision record's binding line that msw-landing-post keeps in `outputs/landing-record.binding`, whose URL the review and the steer cite. Then it fetches, requires the record's head to be the PR head and `origin/mintswarm/<issue>-<slug>`, and runs the full check: green checks (every bucket `pass` or `skipping`, at least one `pass`) and a non-empty changed-path list with no `PROTECTED` path, renames counted on both sides. Only then does it wait for a mergeable state, post the keeper's APPROVE review and approval steer citing the landing record, run `mintswarm-server tool land --issue <issue>` through `msw_land` with the job's address and review artefact numbers, so the keeper's land operation resolves the threads an address round fixed or a later passing review round accepted, and close the job out with `finish.sh` (Session procedure, steps 6 and 13).

**Facts:** once `tool land` merged, `msw_land` records `pr_merged` at its `merged_at` and, when it prints `closes: #<issue>`, the item root; a fact that was not recorded still lets `finish.sh` run. Last, the keeper's APPROVE review is the landing's `decision_taken` (`tool fact decision --kind landing_approval --actor-kind delegated`, the `html_url`, `submitted_at` and login from the review POST's answer). Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

**Refusals:** `factory-branch`, `no-job-dir`, `no-landing-record` (checked offline before any tracker call: `outputs/landing-record.binding` is missing or holds no URL), `pr-not-found`, `head-mismatch`, `not-mergeable`, and the codes of `preconditions.py landing`: `record-tool`, `floor-hit`, `low-confidence`, `hard-trigger`, `head-mismatch`, `checks-not-green`, `no-changes`, `protected-path`, `unreadable-input`; and `fact-not-recorded`, last. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` stays with the maintainer through review. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `preconditions.py`, the fail-closed checks every judged and approval skill runs, with its constants (threshold, waivers and the `PROTECTED` list), and `selftest.py`, the `session-skills-selftest` gate.
