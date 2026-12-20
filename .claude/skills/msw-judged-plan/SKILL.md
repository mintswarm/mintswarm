---
name: msw-judged-plan
description: "Approve a mintswarm plan under the maintainer's standing judged-80 policy, only when its fail-closed checks pass; otherwise it refuses and the plan goes to msw-plan-package."
allowed-tools: Bash(bash ${CLAUDE_SKILL_DIR}/judged-plan.sh *)
---

# msw-judged-plan

Run:

```
bash ${CLAUDE_SKILL_DIR}/judged-plan.sh ISSUE SLUG ASSESSMENT
```

Run it only after `msw-save-output plan-floor` has run on the plan that left the artefact review rounds (Session procedure, step 23, in `.mintswarm/dogfood/github/README.md`), `--widened` revisions included: the plan decision reads that run's `outputs/screen.json`.

While an unsafe verdict's return is open, it refuses before anything else. Otherwise it runs the plan decision once, checks the assessment's safety verdicts, then runs `preconditions.py plan` on the record it wrote: a usable floor that is clean, or whose only hit is `blocking-questions` that a keeper Q&A record answers word for word (a bee one only before the cut-over); confidence of at least 80; no hard trigger but `credentials`, `not-revertible` or `weakens-safeguard`; the plan digest and the job base bound; no `duplicate` or `contradicts` row in the plan's related list, whether or not a question names it; no unsafe safety verdict in the assessment; and a safe one on each of those three triggers the judge lists and on each footprint file that a glob of `pipeline.landing.protected_paths` in `.mintswarm/config.yaml` at the job base matches, case-insensitively, and on each gate change: each `gate_changes` entry, and each declared path that is the config or that a `pipeline.gates.run` command there names, with or without an entry. For a job base whose config has no `protected_paths` key, the globs of the work branch's config count instead.

**Experimental exemption:** a plan whose every footprint path, the manifests of its new dependencies included, lies in a folder of `pipeline.experimental_folders` at the job base needs no person's approval. For it the judgement is ignored, an unusable one included, and so is every floor rule but `footprint`, `external-steps` and `blocking-questions`, each of which must have a result; only a `blocking-questions` hit can be answered, by a Q&A record as above. The record's binding and the related list still count. A protected path keeps its safety verdict: without a safe one the plan is refused, and the judgement's other verdicts do not count. The approval record then names the exemption on a line of its own.

Only when these checks pass does it publish the decision, the shadow record and the TL;DR, post the keeper's `plan approved` record with the plan digest (Session procedure, step 14 layout), and set `plan approved`, then `implementing`. When the job already holds an approved plan under `held/artefacts`, that copy is replaced, so that landing reads the plan approved last.

**Facts:** last, the keeper's record is the plan's `decision_taken` (`tool fact decision --kind plan_approval --actor-kind delegated`, the record's URL and `created_at`). Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

On a refusal only the plan artefact, the plan's assessment artefact and the analysis, published again from its result record, are published, which the publish helper never publishes twice with identical bytes. After `unsafe-verdict` and `missing-verdict`, do what "Safety verdicts" below says; after any other refusal of the checks, send the plan to the maintainer with msw-plan-package.

**Safety verdicts:** a protected path or a gate change never by itself sends a plan to the maintainer (`.mintswarm/dogfood/github/README.md`, "Returned verdicts"):

- `unsafe-verdict`: the judge gives an unsafe safety verdict, or an earlier return is still open. The message gives the return's number. Run the plan stage on `inputs/return-plan.md`, then the plan review rounds from round 1, `msw-save-output plan-floor` and assess again.
- `missing-verdict`: the judge gives no safety verdict on the subjects the message names. Run assess once more, naming them in its dispatch, then this skill on the new assessment.

When the message says to run msw-plan-package, the three returns or the one rerun are used up: run it, and the plan goes to the maintainer.

**Refusals:** `factory-branch`, `no-job-dir`, `document-invalid`, and the codes of `preconditions.py plan`: `record-tool`, `digest-mismatch`, `base-mismatch`, `related-stop`, `floor-hit`, `unanswered-question`, `low-confidence`, `hard-trigger`, `unsafe-verdict`, `missing-verdict`, `unreadable-input`; and `fact-not-recorded`, last. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

The command names the script beside this skill through `${CLAUDE_SKILL_DIR}`, so the copy that runs is the one Claude Code loaded this skill from, whatever the shell's directory; the script resolves its helpers from its own location. It refuses with `refused: factory-branch` before any write when its checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, which catches an accidental run of a job's copy but not an edited copy: every change to `.claude/skills/` is guarded by review and by the landing judge's safety verdict, without which the keeper lands none. A failed or interrupted run is resumed by invoking the skill again.
