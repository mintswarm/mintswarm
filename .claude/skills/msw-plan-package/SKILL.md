---
name: msw-plan-package
description: "Send a mintswarm plan to the maintainer: publish the plan and its assessment, run the plan decision, post the shadow record, TL;DR and approval package, and assign the owner. Use when a plan is not judged-approved, or with --widened for a widened footprint."
allowed-tools: Bash(bash .claude/skills/msw-plan-package/plan-package.sh *)
---

# msw-plan-package

Run:

```
bash .claude/skills/msw-plan-package/plan-package.sh ISSUE SLUG ASSESSMENT NOTE_FILE [--widened]
```

ASSESSMENT is the assess stage's saved document or transcript, and `""` under the approval mode `human` (below). NOTE_FILE is an optional remark in Markdown, shown in a folded block of its own: give `""` or an empty file for none, which is the usual case, since the package already holds what `.mintswarm/dogfood/plan-approval/README.md` ("The approval package") lists. The script publishes the plan artefact, the plan's assessment artefact and, again, the analysis (from `inputs/artefacts/analysis.result.json`; identical bytes reuse its round) from their result records through the publish helper (`.mintswarm/dogfood/github/publish.sh`), all before any comment is posted, runs `tool plan-decision` once into `outputs/decision.json`, publishes it as the plan's `decision` artefact with its kind given, posts the shadow record and the TL;DR comment as the bee, records the plan verdict band, posts the package with the plan's sha256 from the plan's binding line on its second line and the binding list (the plan's, the analysis's and the decision's binding lines, without their URLs) directly below that digest line, assigns the issue's owner, writes the pipeline state and sets `awaiting approval` (Session procedure, steps 9 and 16).

Run it only after `msw-save-output plan-floor` has run on the plan that left the artefact review rounds (Session procedure, step 23), `--widened` revisions included: the package reads that run's `outputs/screen.json` and `outputs/floor-run1.json`.

**Approval mode `human`** (`pipeline.plan.approval.mode` at the job base): no floor, assessment or decision ran, so the script publishes only the plan and the analysis, posts the TL;DR comment and then the package, and goes on as in the other modes. The package leaves out the confidence, the doubts, the floor hits and the Mode line, and its binding list has no `decision` entry. A given ASSESSMENT fails with exit 2 before anything is published.

A job without `inputs/artefacts/analysis.result.json` fails before the script publishes or posts anything.

**The review line:** the package shows the review line from `outputs/review-line.json` of the job, which the session writes when the plan's review rounds end (Session procedure, step 23, "The review line"), bound by its `sha256` to the laid-out `inputs/artefacts/plan.md`. Right after the analysis record's check, `package.py review JOB plan` checks it: when it is missing, malformed or of another plan revision, the script fails naming the file, before the decision, any publish, the shadow record or the TL;DR comment. Write the file from the published rounds, then run the skill again.

**Wording:** the package's text and order are the template `.mintswarm/pipelines/templates/packages/plan.md` of this checkout, rendered over the data `package.py plan` gathers; edit the template to change them. The blocks it shares with the design and decomposition packages are in `parts.md` beside it, and the TL;DR comment is the template `tldr.md` there. The script writes the lines the plane reads: those down to the end of the binding list, the Mode line and the Commands section `mintswarm-server approvals commands plan` prints.

**What a remark may not hold**, since it could end its block early, hide what follows or hold words Markdown does not show:

- a `<details>` or `</details>` tag;
- a code fence that is not closed, or that is not at the start of its line, as in a list item;
- outside a closed code fence, any HTML, such as `<pre>`, `<?` or a comment `<!-- … -->`, and inside one a comment that does not close on its line; a link as `<https://…>` is fine.
- outside a closed code fence, a line that opens, after any quote or list markers or task checkbox, as a link or footnote definition `[label]:`, so a reference link is written inline instead; the refusal names the line;
- outside a closed code fence, a link or image without text, such as `[](x)`; the refusal names the line;
- a code fence whose opening line has more than one word after its run of backticks or tildes, such as `` ```sh words ``; the refusal names the line;
- outside a closed code fence, a table row with more cells than its header, a table in a list item included; the refusal names the line.

These are refused in the plan and decomposition remark, in the design and PR package texts and in the PR description's texts and notes, which `msw-ship` checks: each names its file or key, and for a remark the line is that of its file.

A remark may name HTML in a code span of one backtick on each side, on one line, at the start of the line or after a space, with any opening round brackets, straight quotes or asterisks between, as long as every backtick of the remark belongs to such a span and it has no other `<`. The exception is a remark with a link `](`, or with a reference `][` or a `$` outside its code spans: no code span may then hold the character that ends it, `)`, `]` or `$`, since it can take in a backtick. So a remark with a link, a span such as `` `f()` `` and HTML in a code span is refused.

**When no package is posted:** a refused remark, a template that does not render, and a package without its one Mode line, with one under `human`, or with a second binding list opener exit 2, naming the remark's file or the template. Nobody is assigned and the issue does not become `awaiting approval`. Fix the remark or the template and run the skill again; the shadow record and the TL;DR comment, which come first, are then posted again. The TL;DR comment is rendered before either is posted, so when `tldr.md` does not render, neither is.

**Safety verdicts:** right after the plan decision, before it refreshes the held copy, posts a comment or assigns anyone, and with `--widened` too, it checks the assessment's safety verdicts, so the package never carries a plan whose return or rerun is due (`.mintswarm/dogfood/github/README.md`, "Returned verdicts"):

- `unsafe-verdict`: the judge gives an unsafe safety verdict, or an earlier return is still open. The message gives the return's number. Run the plan stage on `inputs/return-plan.md`, then the plan review rounds from round 1, `msw-save-output plan-floor` and assess again.
- `missing-verdict`: the judge gives no safety verdict on the subjects the message names. Run assess once more, naming them in its dispatch, then this skill on the new assessment.

After three answered returns, or when the rerun still lacks a verdict, the script says so and posts the package.

**Facts:** last, it records the package as the plan's `decision_requested` (`tool fact request --kind plan_approval --stage plan`, the package's URL and GitHub's `created_at`), then imports the journal into the plane's facts table (`mintswarm-server facts import`, `msw_facts_import`), so the plane's approvals find the request, its run and the plan judge's score there. Every fact call runs; when one or the import fails, a missing plane settings file included, the script prints `fact not recorded: …` and, after its last tracker write, refuses `fact-not-recorded`: the tracker writes stand, and only the fact is missing.

`--widened` publishes the edited plan as the next plan round and refreshes the held copy the landing stage reads.

**Attention list:** once the script has assigned the owner, call `mcp__mintswarm-session__attention_add` with the issue's full URL and `plan approval` (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).

**Refusals:** `document-invalid`, `no-job-dir`, `unsafe-verdict`, `missing-verdict`, `digest-mismatch`, `base-mismatch`, `unreadable-input`, `fact-not-recorded`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.

This skill's directory owns `plan-record.sh` (the decision and its records, shared with msw-judged-plan) and `package.py` (the band, the data of the TL;DR comment and of the plan, design, decomposition and PR packages, and the check of a finished package).
