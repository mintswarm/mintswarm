---
name: msw-address
description: "Push one address round of a mintswarm job with tool address: commit the round's staged work, push, publish the address document, lay out the next review's inputs and dependency inputs."
allowed-tools: Bash(bash .claude/skills/msw-address/address.sh *)
---

# msw-address

Run:

```
bash .claude/skills/msw-address/address.sh ISSUE SLUG ROUND TITLE ADDRESS [--force-with-lease=SHA] [--workflows-write]
```

Fetches the work branch, mints one bee token and runs `tool address --worktree . ROUND` from the job's worktree (Session procedure, "Address round (address)"; `.mintswarm/dogfood/README.md`, "Address"). ADDRESS is the address round's saved document or transcript. After a rebase round, pass `--force-with-lease=<sha the branch has on GitHub>`; without it address never forces. Then it runs the dependency-inputs step. A failed round is resumed by invoking the skill again. The address artefact's binding line, which `tool address` prints as its `address-artefact` step, is appended to the job's `.mintswarm/job/address-bindings`, even when a later step fails, so the keeper's land operation (`mintswarm-server tool land`, which msw-land and msw-judged-land run) finds the round by its number and resolves the threads it fixed.

**Refusals:** `no-job-dir`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.
