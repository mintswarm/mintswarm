---
name: msw-save-output
description: "Save a stage's output (analysis, plan, design or decomposition) into its mintswarm job and lay it out for the next stage. Use right after an analyse, plan, design or decompose stage returns."
allowed-tools: Bash(bash .claude/skills/msw-save-output/save-output.sh *)
---

# msw-save-output

Run:

```
bash .claude/skills/msw-save-output/save-output.sh analysis|plan|design|decomposition ISSUE SLUG DOCUMENT [--round N]
```

DOCUMENT is the stage's saved markdown document (its first bytes are `#`, or `---` and a line feed, the opening line of its frontmatter) or the harness transcript, which `tool save-output --round N` saves. The document goes to `outputs/<kind>.md` and `inputs/artefacts/<kind>.md`.

- **analysis:** publishes the `Analysis` artefact, writes the short title with `tool field short-title set` when the analysis has one, sets the Pipeline state to Planning and the state to `planning` (`.mintswarm/dogfood/plan-approval/README.md`, "Sizes").
- **plan:** runs the dependency screen (`screen.py plan`) and `tool plan-floor` once, keeps the floor as `outputs/floor-run1.json`, and sets `planning`.
- **design**, **decomposition:** saved and laid out only.

**Refusals:** `document-invalid` (neither a saved document nor a transcript), `no-job-dir`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.
