---
name: msw-plan-package
description: "Send a mintswarm plan to the maintainer: publish the plan and its assessment, run the plan decision, post the shadow record, TL;DR and approval package, and assign the owner. Use when a plan is not judged-approved, or with --widened for a widened footprint."
allowed-tools: Bash(bash .claude/skills/msw-plan-package/plan-package.sh *)
---

# msw-plan-package

Run:

```
bash .claude/skills/msw-plan-package/plan-package.sh ISSUE SLUG ASSESSMENT NOTE_FILE [--widened]
```

ASSESSMENT is the assess stage's saved document or transcript. NOTE_FILE holds the package's own lines (approach and footprint in brief, size, glossary changes, and the open questions, rendered from the plan's frontmatter with `runner-at-base.sh frontmatter render <plan path> --key questions`), as `.mintswarm/dogfood/plan-approval/README.md` ("The approval package") lists them, but not the related list: the script appends the plan's related list, rendered by `tool frontmatter render --key related`, after the list items, and ends the package with the Commands section `mintswarm-server approvals commands plan` prints, so NOTE_FILE leaves both out. The script publishes the plan artefact, the plan's assessment artefact and, again, the analysis (from `inputs/artefacts/analysis.result.json`; identical bytes reuse its round) from their result records through the publish helper (`.mintswarm/dogfood/github/publish.sh`), all before any comment is posted, runs `tool plan-decision` once into `outputs/decision.json`, publishes it as the plan's `decision` artefact with its kind given, posts the shadow record and the TL;DR comment as the bee, records the plan verdict band, posts the package with the plan's sha256 from the plan's binding line on its second line, the binding list (the plan's, the analysis's and the decision's binding lines, without their URLs) directly below that digest line, and the floor's hits and the confidence, assigns the issue's owner, writes the pipeline state and sets `awaiting approval` (Session procedure, steps 9 and 16).

Run it only after `msw-save-output plan-floor` has run on the plan that left the artefact review rounds (Session procedure, step 23), `--widened` revisions included: the package reads that run's `outputs/screen.json` and `outputs/floor-run1.json`.

A job without `inputs/artefacts/analysis.result.json` fails before the script publishes or posts anything.

**Safety verdicts:** right after the plan decision, before it refreshes the held copy, posts a comment or assigns anyone, and with `--widened` too, it checks the assessment's safety verdicts, so the package never carries a plan whose return or rerun is due (`.mintswarm/dogfood/github/README.md`, "Returned verdicts"):

- `unsafe-verdict`: the judge gives an unsafe safety verdict, or an earlier return is still open. The message gives the return's number. Run the plan stage on `inputs/return-plan.md`, then the plan review rounds from round 1, `msw-save-output plan-floor` and assess again.
- `missing-verdict`: the judge gives no safety verdict on the subjects the message names. Run assess once more, naming them in its dispatch, then this skill on the new assessment.

After three answered returns, or when the rerun still lacks a verdict, the script says so and posts the package.

**Facts:** last, it records the package as the plan's `decision_requested` (`tool fact request --kind plan_approval --stage plan`, the package's URL and GitHub's `created_at`). Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

`--widened` publishes the edited plan as the next plan round and refreshes the held copy the landing stage reads.

**Attention list:** once the script has assigned the owner, call `mcp__mintswarm-session__attention_add` with the issue's full URL and `plan approval` (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).

**Refusals:** `document-invalid`, `no-job-dir`, `unsafe-verdict`, `missing-verdict`, `digest-mismatch`, `base-mismatch`, `unreadable-input`, `fact-not-recorded`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `plan-record.sh` (the decision and its records, shared with msw-judged-plan) and `package.py` (band, TL;DR and floor-hit text).
