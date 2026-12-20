---
name: msw-landing-post
description: "Record a mintswarm landing decision: run tool landing-decision through runner-at-base.sh, publish the landing artefact and the landing decision record through the publish helper, comment on the PR and set its verdict band. Use after msw-landing-pre and the landing stage."
allowed-tools: Bash(bash .claude/skills/msw-landing-post/landing-post.sh *)
---

# msw-landing-post

Run:

```
bash .claude/skills/msw-landing-post/landing-post.sh ISSUE SLUG
```

Steps 5 and 6 of the landing sequence in the docstring of `.mintswarm/dogfood/landing/decision.py`: runs the landing decision as `tool landing-decision` through `runner-at-base.sh`, at the head msw-landing-pre recorded, publishes `outputs/landing.md` as a `landing` artefact and `outputs/landing.json`, the landing decision record, as a `decision` artefact, each with its kind given through the publish helper (`.mintswarm/dogfood/github/publish.sh`), keeps the decision record's binding line in `outputs/landing-record.binding` for msw-judged-land, posts the decision's comment on the PR as the bee with the artefact URLs, and sets the PR's verdict band with `msw-state.py verdict set` (Session procedure, step 16).

**Safety and steer verdicts:** it refuses `unsafe-verdict` before anything else while a landing return is open. After it has posted the comment, it checks the judge's safety verdicts on each protected path and waived hard trigger, and its steer verdicts on each steer of the landing record (`.mintswarm/dogfood/github/README.md`, "Returned verdicts"). On a refusal `mintswarm/landing` stays in progress:

- `unsafe-verdict`: a safety verdict is unsafe, or the PR does not follow a trusted person's steer. The PR is returned, and the message gives the return's number. Run the implement stage on `inputs/return-landing.md`, then msw-address, a review round, msw-landing-pre and the landing judge.
- `missing-verdict`: a verdict is missing, or a steer verdict names a URL that the record does not list or returns an untrusted person's steer. Run the landing judge once more, naming the subjects of the message in its dispatch, then this skill again.

After three answered returns, or when the rerun still lacks a verdict, it says so and goes on, and the PR takes its route to the maintainer.

**Keeper check:** it keeps the landing artefact's binding line in `outputs/landing-artefact.binding` for msw-pr-ready. When the floor layer of `landing.json` is not usable or has a hit other than `steers`, `mintswarm/landing` is set to `failure` on the landing head, titled `Landing floor: <rules> hit` (or `unusable`), with `landing.json` as the text and the landing artefact as the details URL; otherwise, on a PR that is no longer a draft (a repeat landing pass, after the PR went ready), it sets the verdict as msw-pr-ready does, with `msw_landing_verdict` of `msw-new-job/common.sh`: `success` when the judged landing's dry run (`mintswarm-server tool land --judged N --dry-run`, N from `outputs/landing-record.binding`) passes and `action_required` otherwise, with the landing artefact as the details URL and `landing.json` as the text. On a draft, which the dry run refuses, it prints `no landing verdict check: …` and the check stays `in_progress` for msw-pr-ready. A post that fails prints `check not posted: …` and the skill goes on.

**Refusals:** `no-job-dir`, `pr-not-found`, `unsafe-verdict`, `missing-verdict`, `digest-mismatch`, `unreadable-input`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.
