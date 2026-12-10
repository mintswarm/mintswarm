---
name: msw-judged-decomposition
description: "Approve a mintswarm decomposition under the maintainer's standing judged-80 policy, only when the decomposition floor is clean and the assessment passes its fail-closed checks, then file the children."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/judged-decomposition.sh *)
---

# msw-judged-decomposition

Run:

```
bash ${CLAUDE_SKILL_DIR}/judged-decomposition.sh ISSUE SLUG ASSESSMENT
```

Runs `tool decomposition-floor` and `preconditions.py decomposition` on the decomposition and the saved assessment: no `duplicate` or `contradicts` row in the decomposition's related list, whether or not a question names it, the floor's exit 0, confidence of at least 80 and no hard trigger but `credentials`. Only then does it publish the decomposition artefact and its assessment artefact from their result records through the publish helper (`.mintswarm/dogfood/github/publish.sh`), publish the analysis again from `inputs/artefacts/analysis.result.json` (identical bytes reuse its round), record the verdict band, post the package with the decomposition's sha256 from its binding line on the second line, the binding list (the decomposition's and the analysis's binding lines, without their URLs) directly below that digest line, and the related list that `tool frontmatter render --key related` renders, and the keeper's `decomposition approved` record, release the issue, file the children with `file-children.py` (`reclassify.py check-parent` before each, the issue type by name from `tracker.kinds`, the components as labels; a child with `existing` is not filed, gets no check-parent and no sub-issue link, and takes its blocked-by links on that issue) and set `implementing` (Session procedure, step 11). A filing that check-parent stops leaves the issue `escalated`. A rerun reuses the package and the record an earlier run posted (`outputs/decomposition-approval.txt`), never files a child the children map holds, and first links each filed child that is not yet a sub-issue; a child is mapped as soon as it is created. The tracker calls run on the bee's own token, which bot-gh.sh mints; the read token in `MSW_TOKEN` reaches only the fact calls.

A job without `inputs/artefacts/analysis.result.json` fails beside the missing-decomposition check, before the floor runs and before anything is published.

**Facts:** `file-children.py` gets a bee token with issues read in `MSW_TOKEN` and, after its last tracker write, records one `link_changed` per sub-issue and per dependency it added; its exit 3 (filed, a fact not recorded) counts as filed. After `implementing`: the package's `decision_requested`, the keeper's record as the `decision_taken` (`--actor-kind delegated`) and the item root, `tool fact --worktree <main checkout> root --outcome decomposed`, ending at the record's `created_at`. Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

**Refusals:** `factory-branch`, `no-job-dir`, `document-invalid`, and the codes of `preconditions.py decomposition`: `related-stop`, `floor-failed`, `low-confidence`, `hard-trigger`, `unreadable-input`; and `fact-not-recorded`, last. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` stays with the maintainer through review. A failed or interrupted run is resumed by invoking the skill again.
