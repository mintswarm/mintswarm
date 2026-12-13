---
name: msw-ship
description: "Ship a mintswarm job's first push with tool ship: commit the staged work, push, open the draft PR, publish the handoff, update the Pipeline state and state, then lay out the dependency inputs."
allowed-tools: Bash(bash .claude/skills/msw-ship/ship.sh *)
---

# msw-ship

Run:

```
bash .claude/skills/msw-ship/ship.sh ISSUE SLUG TITLE BODY_FILE HANDOFF [--round N] [--refs] [--workflows-write]
```

Fetches the work branch, mints one bee token with `mintswarm-server token` and runs `tool ship` from the job's worktree (Session procedure, "First push (ship)"; `.mintswarm/dogfood/README.md`, "Ship"). HANDOFF is the implement stage's saved document or transcript. Pass `--refs` when the plan has external steps (step 8), `--workflows-write` when the change touches `.github/workflows/`. The body file is written as step 2 of the Session procedure says: the implement reply is saved first with `runner-at-base.sh save-output`, and the PR description is followed by the `## Verification` section `runner-at-base.sh frontmatter render <saved handoff> --key verification` prints from it, since the handoff's prose holds no verification table; pass that same saved handoff as HANDOFF. It must not hold a closing line: ship adds `Closes #N` or `Refs #N`. HANDOFF must read as a handoff with its `verification` list, or ship stops at its `handoff` step and writes nothing there. Then it runs the dependency-inputs step. A failed ship is resumed at its failed step by invoking the skill again.

**Keeper check:** after the push, `mintswarm/gates` is set to `success` or `failure` on the pushed head from the gates round kept at that head (`results.summary.failed` of its `gates.ctrf.json`, the report as the text), when one was kept (`--local-gates`); otherwise it prints `no gates check: …`. A post that fails prints `check not posted: …` and the skill goes on (`.mintswarm/dogfood/github/README.md`, "Keeper checks").

**Refusals:** `no-job-dir`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `deps.sh`, the dependency-inputs step msw-address calls too.
