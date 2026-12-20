---
name: msw-save-output
description: "Save a stage's output (analysis, plan, design or decomposition) into its mintswarm job and lay it out for the next stage. Use right after an analyse, plan, design or decompose stage returns."
allowed-tools: Bash(bash .claude/skills/msw-save-output/save-output.sh *)
---

# msw-save-output

Run:

```
bash .claude/skills/msw-save-output/save-output.sh analysis|plan|design|decomposition ISSUE SLUG DOCUMENT [--round N]
bash .claude/skills/msw-save-output/save-output.sh plan-floor ISSUE SLUG
```

DOCUMENT is the stage's saved markdown document, whose first bytes are `---` and a line feed, the opening line of its frontmatter, or the harness transcript; `tool save-output --round N` saves either, the saved document with `--text`. The document goes to `outputs/<kind>.md` with its result record `outputs/<kind>.result.json` beside it, and `tool job-inputs` lays both out in `inputs/artefacts/`.

- **analysis:** publishes the analysis artefact from its result record through the publish helper (`.mintswarm/dogfood/github/publish.sh`), writes the short title with `tool field short-title set` when the analysis has one, sets the pipeline state to Planning and the state to `planning` (`.mintswarm/dogfood/plan-approval/README.md`, "Sizes").
- **plan:** sets `planning`, and runs no screen and no floor: a plan revision goes through the artefact review rounds first (Session procedure, step 23, in `.mintswarm/dogfood/github/README.md`). It lays out the earlier returns in `inputs/returns/`; a changed plan answers an open return and removes `inputs/return-plan.md`, and an unchanged one leaves it open.
- **plan-floor:** run once on the plan that leaves the artefact review rounds (Session procedure, step 23), `--widened` revisions included. It runs the dependency screen (`tool screen plan`) and `tool plan-floor` once on the job's laid-out `inputs/artefacts/plan.md`, keeps the floor as `outputs/floor-run1.json`, and sets `planning`. Under the approval mode `human` (`pipeline.plan.approval.mode` at the job base) the floor does not run: it runs the screen alone and sets `planning`. While the plan's return for an unsafe verdict is open, it refuses `unsafe-verdict` before the screen and the floor ("Returned verdicts" there). Without a laid-out plan it fails with exit 2, naming the missing file.
- **decomposition:** saved and laid out. It lays out the earlier returns and answers an open one as **plan** does, with `inputs/return-decomposition.md`.
- **design:** saved and laid out only.

**Refusals:** `document-invalid` (neither a saved document that opens with its frontmatter nor a transcript, or one `tool save-output` refuses), `no-job-dir`, `unsafe-verdict`, and for **plan-floor** `unreadable-input` (the config at the job base does not read). Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.
