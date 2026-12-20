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

Runs `tool decomposition-floor` and `preconditions.py decomposition` on the decomposition and the saved assessment: no `duplicate` or `contradicts` row in the decomposition's related list, whether or not a question names it, the floor's exit 0, confidence of at least 80, no hard trigger but `credentials`, `not-revertible` or `weakens-safeguard`, and a safe safety verdict on each of those the judge lists. Only then does it publish the decomposition artefact and its assessment artefact from their result records through the publish helper (`.mintswarm/dogfood/github/publish.sh`), publish the analysis again from `inputs/artefacts/analysis.result.json` (identical bytes reuse its round), record the verdict band, post the package and the keeper's `decomposition approved` record, release the issue, file the children with `mintswarm-server tool file-tickets` (the plane's `file_tickets` built-in, run as the keeper at the work branch's tip, with the record's URL and the decomposition artefact's number: it refuses a parent that is neither a plan nor a design issue before any write, files each child with its issue type and its trusted and component labels, links it as a sub-issue, and adds its blocked-by links; a child with `existing` is not filed and takes its blocked-by links on that issue) and set `implementing` (Session procedure, step 11). The tool's exit 3 (`outcome: partial`) runs it again, three rounds in all; any other non-zero exit, or a third partial round, leaves the issue `escalated`. A rerun reuses the package and the record an earlier run posted (`outputs/decomposition-approval.txt`), and the tool finds the children an earlier run filed by their first body line, so it files no child twice.

**The package** comes from the template `.mintswarm/pipelines/templates/packages/decomposition.md` of the checkout, the one a decomposition for the maintainer uses (`msw-package-request`); its first line says that the session takes this decision. The script writes the decomposition's sha256 from its binding line on the second line, the binding list (the decomposition's and the analysis's binding lines, without their URLs) directly below it, and the Commands section `mintswarm-server approvals commands decomposition` prints. When the template does not render, it exits 2 naming it, with no package, no approval record and no child filed.

**The binding of the assessment:** once the verdict check has passed and the floor has run, the script writes the decomposition's sha256 to `outputs/assessment.decomposition.sha256`, which says that the saved assessment was made for this decomposition. So give it the assessment of the decomposition that is laid out. An assessment belongs to the decomposition it was first given for, whatever its file is called and whatever white space differs: given again after a revision, it is refused with `digest-mismatch`, before the saved assessment or its binding changes. Run `assess-decomposition` on the revision, then this skill on the new document. A new assessment whose text happens to be the old one's is refused as well, since the two cannot be told apart: run the judge once more. `msw-package-request` posts a package for the maintainer only with that binding.

A job without `inputs/artefacts/analysis.result.json` fails beside the missing-decomposition check, before the floor runs and before anything is published.

**Safety verdicts:** the judge lists `weakens-safeguard`, with a verdict, when a child asks for a weakening that neither the parent issue nor a maintainer decision asks for (`.mintswarm/pipelines/agents/assess-decomposition.md`). It lists no other waived trigger, and a listed one is checked all the same (`.mintswarm/dogfood/github/README.md`, "Returned verdicts"):

- `unsafe-verdict`: the judge gives an unsafe safety verdict, or an earlier return is still open. The message gives the return's number. Run the decompose stage on `inputs/return-decomposition.md`, save its revision with `msw-save-output decomposition`, then run the decomposition review rounds from round 1, the decomposition floor and the assessment again.
- `missing-verdict`: the judge gives no safety verdict on the triggers the message names. Run the assessment once more, naming them in its dispatch, then this skill on the new assessment.

When the message says that it is not approved, the three returns or the one rerun are used up: post the approval package with `msw-package-request` (step 11, item 4), and the decomposition goes to the maintainer.

**Facts:** the tool prints one `fact <issue> <json>` line per sub-issue and per dependency it added, and the script records each with `tool fact append`, whatever the tool's exit; no token is put in `MSW_TOKEN` for it, since the keeper mints its own. After `implementing`: the package's `decision_requested`, the keeper's record as the `decision_taken` (`--actor-kind delegated`) and the item root, `tool fact --worktree <main checkout> root --outcome decomposed`, ending at the record's `created_at`. Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

**Attention list:** once the script has released the issue, call `mcp__mintswarm-session__attention_remove` with the issue's full URL (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).

**Refusals:** `factory-branch`, `no-job-dir`, `document-invalid`, `digest-mismatch` (the assessment of another decomposition), and the codes of `preconditions.py decomposition`: `related-stop`, `floor-failed`, `low-confidence`, `hard-trigger`, `unsafe-verdict`, `missing-verdict`, `unreadable-input`; and `fact-not-recorded`, last. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` is guarded by review and by the landing judge's safety verdict, without which the keeper lands none. A failed or interrupted run is resumed by invoking the skill again.
