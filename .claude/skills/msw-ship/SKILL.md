---
name: msw-ship
description: "Ship a mintswarm job's first push with tool ship: commit the staged work, push, open the draft PR, publish the handoff, update the Pipeline state and state, then lay out the dependency inputs."
allowed-tools: Bash(bash .claude/skills/msw-ship/ship.sh *)
---

# msw-ship

Run:

```
bash .claude/skills/msw-ship/ship.sh ISSUE SLUG TITLE DATA_FILE HANDOFF [--round N] [--refs] [--workflows-write]
```

Fetches the work branch, mints one bee token with `mintswarm-server token` and runs `tool ship` from the job's worktree (Session procedure, "First push (ship)"; `.mintswarm/dogfood/README.md`, "Ship"). HANDOFF is the implement stage's saved document or transcript. Pass `--refs` when the plan has external steps (step 8), `--workflows-write` when the change touches `.github/workflows/`. Then it runs the dependency-inputs step.

**Description:** the PR's description is the template `.mintswarm/pipelines/templates/pull-request/description.md` of this checkout, rendered over DATA_FILE and the `verification` of HANDOFF. DATA_FILE is a JSON file the session writes:

```json
{
  "summary": "What the change does, in one line.",
  "changes": ["One line of Markdown per change."],
  "notes": [{ "title": "Deviations from the plan", "text": "Markdown of any number of lines." }]
}
```

`notes` is optional; each gets a section of its own. The texts are the session's own Markdown: an open code fence, a `<details>` tag or other HTML outside a code span is refused, naming the key. No line may be a closing line: ship adds `Closes #N` or `Refs #N` as the last line.

When the description cannot be rendered, ship stops before anything is pushed: the script renders it before it mints the token, and `tool ship` itself stops at its `handoff` step, before the push, when HANDOFF does not read as a handoff with its `verification` list. A DATA_FILE that is refused, a HANDOFF without that list and a failed render exit 2 with a `nothing is pushed: …` line, the last naming the template to mend. A failed ship is resumed at its failed step by invoking the skill again, which renders the description again; a PR already open keeps its own.

**Keeper check:** after the push, `mintswarm/gates` is set to `success` or `failure` on the pushed head from the gates round kept at that head (`results.summary.failed` of its `gates.ctrf.json`, the report as the text), when one was kept (`--local-gates`); otherwise it prints `no gates check: …`. A post that fails prints `check not posted: …` and the skill goes on (`.mintswarm/dogfood/github/README.md`, "Keeper checks").

**Refusals:** `no-job-dir`; `document-invalid` when HANDOFF is neither a saved document nor a transcript that reads, with nothing pushed. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `deps.sh`, the dependency-inputs step msw-address calls too.
