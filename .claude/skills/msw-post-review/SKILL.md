---
name: msw-post-review
description: "Post a saved mintswarm review round: publish the review artefact through the publish helper, post the PR review and its inline findings once, and keep the round. Use after every review round, before the next."
allowed-tools: Bash(bash .claude/skills/msw-post-review/post-review.sh *)
---

# msw-post-review

Run:

```
bash .claude/skills/msw-post-review/post-review.sh ISSUE SLUG ROUND [--no-address]
```

Requires `outputs/review.md` to be review round ROUND, opening with its frontmatter and titled `# Review round ROUND:` on its first line after it, and its result record `outputs/review.result.json` beside it.

**Texts:** the round, its inline findings and the check's annotations are the templates `review.md`, `finding.md` and `annotation.md` under `.mintswarm/pipelines/templates/pull-request/` of this checkout, rendered over the data `fmt-review.py review` gathers from the saved review. Text of a finding keeps its code spans, and the rest of it is shown as plain text. Code writes the lines that are read back: the marker `<!-- mintswarm: review round ROUND -->` above the round, and the first line of an inline finding, with its id and round. A verdict that contradicts the findings, `changes_required` without one or `pass` with a blocker, is shown as the findings decide, with a line on stderr. Everything is rendered once before anything is published or posted: a review that gives no data, such as one whose `findings` are `null` or absent, and a failed render exit 2 with nothing published or posted, the latter naming the template to mend.

Then it lays both files out under `inputs/artefacts/` with `tool job-inputs`, so the next address round reads the findings from `inputs/artefacts/review.md`; publishes it as the issue's `review` artefact from its result record through the publish helper (`.mintswarm/dogfood/github/publish.sh`) and appends the artefact's binding line to the job's `.mintswarm/job/review-bindings`, so the keeper's land operation reads the round by number and lets a passing round accept the disputes before it, posts it on the PR as a bee `COMMENT` review unless a review of the bee's already opens with the round's marker, posts each `PATH:LINE` finding of the frontmatter's `findings` inline on the head commit (anchored to its file when the line is outside the diff; a finding whose id is not one capital letter and digits is in the round and the check only, with a line on stderr), and keeps the round with `tool keep-round`. Pass `--no-address` for the last round before landing.

**Rerun:** it renders and publishes again. The same document keeps its artefact, and an identical binding line is added to `review-bindings`; a round already posted is recognised by its marker, so neither it nor its findings are posted again, and the check and the keeping still run.

**Keeper check:** before keeping the round, `mintswarm/review` is set on the worktree's `HEAD`, the reviewed commit: `success` when the frontmatter's `findings` are empty, `failure` otherwise, titled `Round ROUND of CAP: …` (`pipeline.review.max_rounds` at the work branch), with the summary from `review-summary.md`, each `PATH:LINE` finding as an annotation (`fmt-review.py annotations`: `failure` for a blocker, `warning` for a major, `notice` otherwise; a finding whose line is below 1 or whose text opens a line with `<!-- mintswarm:` gets none), the review frontmatter as the text and the review artefact as the details URL. A post that fails prints `check not posted: …` and the skill goes on. After keeping the round, it writes ROUND to `.mintswarm/job/address-due`, the round the next address round answers, or with `--no-address` removes that file. Run msw-check `review ROUND` before dispatching the review stage, for the `in_progress` post.

**Refusals:** `round-mismatch`, `no-result-record`, `no-job-dir`, `pr-not-found`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `keep.sh`, which keeps the round, and `fmt-review.py`, which msw-ship and msw-address call too.
