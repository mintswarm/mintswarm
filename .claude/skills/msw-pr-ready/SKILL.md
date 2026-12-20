---
name: msw-pr-ready
description: "Mark a mintswarm job's PR ready for review: post the approval package, mark ready, request review from the code owners, assign them and update the Pipeline state and state."
allowed-tools: Bash(bash .claude/skills/msw-pr-ready/pr-ready.sh *)
---

# msw-pr-ready

Run:

```
bash .claude/skills/msw-pr-ready/pr-ready.sh ISSUE SLUG DATA_FILE
```

Run it only after msw-landing-post has completed on the current head without refusing a return or a rerun; when the job had a landing pass, the script checks this before it posts anything.

Renders the approval package, resolves the PR's settled review threads, posts the package on the PR (Session procedure, step 4), marks the PR ready, runs `mintswarm-server request-review` (as the keeper, through `runner-at-base.sh`) and `assign-approvers.py assign … pr` at the job base, writes the Pipeline state `Awaiting approval, PR #N` and sets `awaiting merge`.

**The data file:** DATA_FILE is a JSON file the session writes:

```json
{
  "decision": "say whether the migration may run in working hours.",
  "change": ["Drafts are kept in a table, one row per author."],
  "external_steps": ["Run the migration on the production database."],
  "links": {
    "review": "https://github.com/OWNER/REPO/pull/9#pullrequestreview-70",
    "others": [{ "label": "Plan", "url": "https://github.com/OWNER/REPO/issues/7/artifacts/2" }]
  }
}
```

- `change` (required): what the change does, a list of one or more texts.
- `links` (required): `review`, the URL of the last review, and the optional `others`, a list of `label` and `url`: the plan artifact and the records step 4 names. Every URL starts with `https://` and holds no space, bracket or angle bracket.
- `decision` (optional): the decision asked for, shown after a fixed lead-in that asks to approve the PR or request changes; leave it out when there is nothing more to ask.
- `external_steps` (optional): the external steps, a list of texts. Leave out ordinary delivery, an entry that only rebuilds, restarts or redeploys the project's own programs (Session procedure, step 8).

Each text is one line of Markdown. It may not hold a `<details>` or `</details>` tag, a code fence that is not closed or not at the start of its line, or any other HTML, such as `<pre>` or a comment `<!-- … -->`; a link as `<https://…>` is fine. It may name HTML in a code span of one backtick on each side, at the start of the text or after a space, with any opening round brackets, straight quotes or asterisks between, as long as every backtick of the text belongs to such a span and it has no other `<`. The exception is a text with a link `](`, or with a reference `][` or a `$` outside its code spans: no code span may then hold the character that ends it, `)`, `]` or `$`, since it can take in a backtick. So a text with a link, a span such as `` `f()` `` and HTML in a code span is refused.

The script adds the confidence, the doubts and the floor hits from `outputs/landing.json` when the job has one, and the plan and landing modes from the config at the job base. The wording and the order are the template `.mintswarm/pipelines/templates/packages/pr.md` of this checkout. An unknown key, a missing one, a wrong type, a refused text and a template that does not render exit 2, naming the data file or the template, with no thread resolved and nothing posted, marked ready or assigned; fix it and run the skill again.

**Keeper check:** after the assignment, `mintswarm/landing` is set on the landing head, with `msw_landing_verdict` of `msw-new-job/common.sh`, from the judged landing's dry run (`mintswarm-server tool land --judged N --dry-run`, N from `outputs/landing-record.binding`, writing nothing): `success` when it passes, the auto-approval band, and `action_required` otherwise, when the PR goes to the maintainer, with the landing artefact of `outputs/landing-artefact.binding` as the details URL and `landing.json` as the text. This is the first landing pass's verdict: the PR was a draft when msw-landing-post ran, and msw-landing-post posts the verdict of a later pass itself. After a floor hit other than `steers`, which msw-landing-post posted, or without the landing record, it prints `no landing verdict check: …`. A post that fails prints `check not posted: …` and the skill goes on.

**Facts:** last, it records the package as the landing's `decision_requested` (`tool fact request --kind landing_approval --stage landing --stage review --stage address`, the package comment's URL and GitHub's `created_at`). Every fact call runs; when one fails, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

**Partial review request:** when `mintswarm-server request-review` exits 3, the other code owners were requested, but an approval group's own code owners could not be asked, as when its only owner opened the PR or has no write access; its note on stderr names the group. The script goes on, writes `review requested in part` in the Pipeline state, assigns, records the fact and, after its last write, refuses `review-partial`: the tracker writes stand, and the skill is not run again for it. Report the noted group to the maintainer. The attention list entry below is still added. Any other failure of the request stops the script there, before the assignment.

**Attention list:** once the script has assigned the code owners, call `mcp__mintswarm-session__attention_add` with the PR's full URL and `PR approval` (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).

**Landing checks:** when the job has a `landing-head`, these come first, in this order, with nothing posted on a refusal (`.mintswarm/dogfood/github/README.md`, "Returned verdicts"):

- `unsafe-verdict`: a return is open, or the newest landing document gives an unsafe safety verdict or a `not_followed` on a trusted person's steer. Run the implement stage on `inputs/return-landing.md`, then msw-address, a review round, msw-landing-pre, the landing judge and msw-landing-post.
- `digest-mismatch`, the job has a newer head than its landing: run msw-landing-pre, the landing judge and msw-landing-post.
- `digest-mismatch`, the landing record is not of the newest landing document: run msw-landing-post.
- `unreadable-input`, as on a first landing pass without msw-landing-post: run msw-landing-post.
- `missing-verdict`: run the landing judge once more, naming the subjects of the message in its dispatch, then msw-landing-post.

A removed `outputs/landing.md` exits 2: run msw-landing-pre, which also removes it when it stops or waits after the facts, then the landing judge and msw-landing-post.

**Settled threads:** directly before it posts the package, the script runs `mintswarm-server tool settle-threads` as the keeper, with the numbers of the job's `address-bindings` and `review-bindings`. It resolves each open thread of the bee whose finding an address round answered `fixed`, or that a later review round without findings accepted, with a reply that names the round, and prints a `resolved:` line for each. Any other open thread refuses `open-threads`, its `open:` line on stderr, with nothing posted and the settled ones left resolved. A thread of the bee needs an address round or a later review round that passes, and a person's own thread needs that person to resolve it; then run the skill again. A thread of the bee with a later comment by anyone but the bee and the keeper, or with 100 comments or more, is cleared only by a person resolving it, whatever the rounds say: its `open:` line ends `, held by a later comment)`. Ask for that resolution instead of running a round. A thread reopened without a comment is resolved again, so whoever wants it held must comment in it. A job whose last review round still has findings, as when the review cap was accepted, settles no dispute of that round: a person resolves those threads.

**Refusals:** `pr-not-found`, `no-job-dir`, `unsafe-verdict`, `missing-verdict`, `digest-mismatch`, `unreadable-input`, `open-threads`, `review-partial`, `fact-not-recorded`; `review-partial` is the refusal when both apply, with the `fact not recorded: …` line on stderr too. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.
