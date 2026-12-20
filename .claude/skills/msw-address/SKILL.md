---
name: msw-address
description: "Push one address round of a mintswarm job with tool address: commit the round's staged work, push, publish the address document, lay out the next review's inputs and dependency inputs."
allowed-tools: Bash(bash .claude/skills/msw-address/address.sh *)
---

# msw-address

Run:

```
bash .claude/skills/msw-address/address.sh ISSUE SLUG ROUND TITLE ADDRESS [--force-with-lease=SHA] [--workflows-write] [--human-review=URL]
```

Fetches the work branch, mints one bee token and runs `tool address --worktree . ROUND` from the job's worktree (Session procedure, "Address round (address)"; `.mintswarm/dogfood/README.md`, "Address"). ADDRESS is the address round's saved document or transcript. After a rebase round, pass `--force-with-lease=<sha the branch has on GitHub>`; without it address never forces. `tool address` resolves the review threads of the findings the round answers `fixed`, right after the push. Then it runs the dependency-inputs step. A failed round is resumed by invoking the skill again. The address artefact's binding line, which `tool address` prints as its `address-artefact` step, is appended to the job's `.mintswarm/job/address-bindings`, even when a later step fails, so the keeper's land operation (`mintswarm-server tool land`, which msw-land and msw-judged-land run) finds the round by its number and resolves whatever threads are left.

**Answer to a human review:** pass `--human-review=URL`, the URL of the review (`https://…#pullrequestreview-N`), only for a round that answers a `CHANGES_REQUESTED` review. The script then posts one comment on the PR as the bee, as its last step: the template `.mintswarm/pipelines/templates/pull-request/answer.md` of this checkout, rendered over the summary and the `responses` of ADDRESS, with the links to the review and to the address artefact. It renders the answer once before `tool address` runs, so an ADDRESS that gives no data and a failed render exit 2 with nothing pushed, the latter naming the template to mend. When only the comment failed, run the skill again; after a success do not, since it would post the answer twice. Asking for the review again and assigning stay the session's steps.

**Returned PR:** while a landing return is open, the saved address document answers it when it gives every returned entry, an unsafe safety verdict or a `not_followed` steer verdict, a `fixed` or `disputed` response under its `S` id: the script keeps it as `address.md` in the return and removes `inputs/return-landing.md`. Any other round runs and pushes as usual, and the script says that the return is still open. For a round that answers a return, ROUND is the number of the review round in `inputs/artefacts/review.md`, and msw-check `address` is not run (`.mintswarm/dogfood/github/README.md`, "Returned verdicts").

**Keeper checks:** after the push, `mintswarm/gates` as msw-ship sets it. For a round that answers a kept bee review round (`.mintswarm/job/address-due`, which msw-post-review writes, holds ROUND, and the newest kept round is `review-ROUND` with its `review.md`), `mintswarm/address` is set to `success` on the commit that round reviewed, titled `Round ROUND: fixed in <commit>` (or `answered, no new commit`), with the address frontmatter as the text and the round's address artefact as the details URL; any other round prints `no address check: …`. `address-due` is removed once `tool address` succeeds. A post that fails prints `check not posted: …` and the skill goes on. Run msw-check `address ROUND` before dispatching the address stage, for the `in_progress` post.

**Refusals:** `no-job-dir`; with `--human-review`, `document-invalid` when ADDRESS is neither a saved document nor a transcript that reads, with nothing pushed. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.
