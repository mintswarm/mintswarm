---
name: msw-message
description: "Render and post one of the mintswarm session's messages on an issue or a pull request: the needs_input questions, the stop at a review cap, the external steps after a merge, a Q&A record, a relayed maintainer decision (steer), or the comment that closes a replaced glossary PR."
allowed-tools: Bash(bash .claude/skills/msw-message/message.sh *)
---

# msw-message

Write the kind's data file outside the repository, then run:

```
bash .claude/skills/msw-message/message.sh KIND NUMBER DATA_FILE [--again | --edit URL]
```

`NUMBER` is the issue or the pull request the comment goes on. The script gathers the data, renders the template, checks the result, looks for the same text on `NUMBER` and posts it. It prints the comment's URL and nothing else on stdout.

| KIND | Posted as | Opened by code with | Use it for |
| --- | --- | --- | --- |
| `needs-input` | the bee | `<!-- mintswarm: note -->` | Session procedure step 7 |
| `review-cap` | the bee | `<!-- mintswarm: note -->` | step 23, at the cap, and a code review at its cap |
| `external-steps` | the bee | nothing | step 8, after the merge |
| `qa-record` | the keeper | the steer marker | the maintainer's answers to questions, step 7, and to a review-cap comment |
| `steer` | the keeper | the steer marker | a maintainer decision that answers no question, also while a job is in flight |
| `glossary-replaced` | the bee | nothing | step 18: it closes the old PR `NUMBER`, then posts |

**Data files.** Each is a JSON object with these keys and no other; `?` marks an optional key. A path is read from the shell's directory. `reason`, `text`, `notes` and `decision` are one line of your own Markdown each; what they may not hold is what `msw-plan-package` lists for its remark.

- `needs-input`: `artefact` (the saved artefact's path), `url` (its full URL), `reason?` (what stopped the job). The blocking questions and the assumptions come from the artefact. Without a blocking question, as after a refusal or a floor hit, `reason` is required.

  ```json
  {"artefact": ".mintswarm/worktrees/mintswarm-1-x/.mintswarm/job/outputs/plan.md", "url": "https://example.invalid/issues/1/artifacts/4"}
  ```

- `review-cap`: `review` (the saved last review's path), `url` (its artefact), `recommendation?` (`choice`, `continue` or `accept`, and `reason`), `reason?` (such as a revision that was not reviewed). The kind, the round and the findings come from the review. The cap of a plan, design or decomposition review is read at the job's base, so its path must lie in a job directory; that of a code review at the work branch.

  ```json
  {"review": ".mintswarm/worktrees/mintswarm-1-x-plan-review/.mintswarm/job/outputs/review.md", "url": "https://example.invalid/issues/1/artifacts/9", "recommendation": {"choice": "continue", "reason": "The one finding left has a small fix."}}
  ```

- `external-steps`: `steps` (each `text` and `details?`, Markdown of any number of lines, such as commands, shown folded), `pr` and `plan` (full URLs).

  ```json
  {"steps": [{"text": "Create the ruleset.", "details": "```sh\nscripts/rules.sh\n```"}], "pr": "https://example.invalid/pull/17", "plan": "https://example.invalid/issues/1/artifacts/4"}
  ```

- `qa-record`: `answers` (each `answer` with either `artefact` and `id`, which read the question from the saved artefact, or `question`), `answered` (`by`, and `url` of the comment for an answer on the tracker or `date`, `YYYY-MM-DD`, for one in the session), `about?`, `asked?` (`label` and `url` of where it was asked), `notes?` (a list). Prefer `artefact` and `id`: `preconditions.py` looks for the question word for word. For an answer to a review-cap comment, link that comment in `asked` and say in `notes` what it does not approve; for an `accept`, `notes` also list each accepted open finding, by id and severity, as a documented limit. The decision notes go into a posted record with `--edit` (**Adding the decision notes**).

  ```json
  {"answers": [{"artefact": ".mintswarm/worktrees/mintswarm-1-x/.mintswarm/job/outputs/plan.md", "id": "q1", "answer": "Per user."}], "answered": {"by": "the maintainer", "date": "2026-12-20"}}
  ```

- `steer`: `words` (the maintainer's words, unchanged, any number of lines), `given` (as `answered`), `about?`, `decision?` (a list: what the words decide).

  ```json
  {"words": "Run the floor first.", "given": {"by": "the maintainer", "url": "https://example.invalid/issues/1#issuecomment-42"}, "decision": ["The floor runs before the assessment."]}
  ```

- `glossary-replaced`: `url` of the PR that proposes the changes again.

**Exact words.** Questions, answers and `words` are posted as block quotes, unchanged but for line ends and blank lines at the start and the end. Text that could hide what follows, that holds a marker, or that Markdown would not show, such as `[q1]: shared`, is shown in a code block inside the quote. Never reword them to fit.

**Wording:** the text and the order are the templates of the same names under `.mintswarm/pipelines/templates/messages/` of this checkout; edit one to change the next such message. Code writes the marker lines.

**The same text again.** `refused: already-posted` (exit 1) means that a comment with the same text stands on `NUMBER`, whoever wrote it, and names the newest one's URL, author and time. After a run whose answer was lost, that is the comment you wanted. When it is a new message in the same words, run the command with `--again`, which does not look and posts it once more. A comment that was edited, or one rendered before the template or the data changed, is no longer the same text: look at the issue yourself before you repeat a run in those cases, or a second comment is posted.

**Adding the decision notes.** For `qa-record` only, `--edit URL` posts nothing: it re-renders the record from the data file that posted it, with a `filed as Decision #N` note added to its `notes` for each decision filed from it (`<label>: filed as Decision #N`, with the decision's part label, when the record yields more than one decision), and edits the keeper's record at `URL` on `NUMBER` in place, as the keeper (Session procedure, step 25). It refuses `not-editable` (exit 1), and writes nothing, unless that comment is the keeper's, opens with the steer marker and differs from the render only by those note lines after its text. When the record already has the render's text, it writes nothing and prints `URL`. A failed or unconfirmed edit exits 2: run the same command again, which writes nothing when the edit landed after all.

**When it fails.** Exit 2 names the cause on stderr. Bad data, a failed render, a refused check, or a failed read or close post nothing: mend what it names and run it again. When the post itself failed, the comment may stand there all the same: run the same command again, without `--again`. `glossary-replaced` on a PR that is closed already does not close it twice, and on a merged PR posts nothing.

**What stays with you:** the assignment and its release, `msw-state`, the Pipeline state, the attention list, refreshing `inputs/issue.md`, deleting `inputs/review-round.md`, deleting the old glossary branch and closing an issue. A note in your own words, with no kind here, is still posted by hand.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the templates from its own location.

This skill's directory owns `message.py`, the data and the checks of the messages.
