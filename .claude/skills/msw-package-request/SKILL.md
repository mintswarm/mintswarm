---
name: msw-package-request
description: "Post the approval package of a mintswarm design, or of a decomposition that goes to the maintainer, rendered from its template, and record its request. Use once a design has left its review rounds and its related check, or once msw-judged-decomposition has refused a decomposition."
allowed-tools: Bash(bash .claude/skills/msw-package-request/package-post.sh *)
---

# msw-package-request

Run:

```
bash .claude/skills/msw-package-request/package-post.sh ISSUE SLUG design DATA_FILE
bash .claude/skills/msw-package-request/package-post.sh ISSUE SLUG decomposition NOTE_FILE
```

The script publishes the job's artefacts from their result records through the publish helper (`.mintswarm/dogfood/github/publish.sh`; identical bytes reuse their round): the design and the analysis, or the decomposition, its assessment and the analysis, recording the decomposition's verdict band as the keeper. Then it renders the package, has `package.py check` read it as the plane does, posts it as the bee, prints `package <URL>`, writes the Pipeline state Status line `Awaiting design approval` or `Awaiting decomposition approval` and `msw-state` `awaiting approval`, and records the request with `package-request.sh`. It assigns nobody: go on with the steps after the package in `.mintswarm/dogfood/design-approval/README.md`, or step 11, item 4, of the Session procedure in `.mintswarm/dogfood/github/README.md`.

**DATA_FILE**, for a design, is a JSON file with these keys and no other. Each text is one line of Markdown:

- `decisions`: the decisions the design takes, in short, at least one; they stand visible, right above the link to the design;
- `summary`: the design's summary and goals, at least one text;
- `decision`, optional: what the approval asks of the maintainer beyond approving, shown on the first line;
- `revision`, optional, for a revised design: what changed and the change request it answers, at least one text.

```json
{"decisions": ["One store per author."], "summary": ["Drafts survive a restart."], "decision": "choose how long drafts are kept."}
```

**NOTE_FILE**, for a decomposition, is an optional remark in Markdown, shown folded: give `""` for none, or a file with the text of the `package:` line `reclassify split` printed (step 11, item 1).

What a text or a remark may not hold is what `msw-plan-package` lists for its remark.

**The review line:** both packages show the review line from `outputs/review-line.json` of the job, which the session writes when the artefact's review rounds end (Session procedure, step 23, "The review line"), bound by its `sha256` to the laid-out `inputs/artefacts/design.md` or `decomposition.md`. Right after the result-record checks, `package.py review JOB KIND` checks it: when it is missing, malformed or of another revision, the script fails naming the file, before the fetch, with nothing published or posted. Write the file from the published rounds, then run the script again.

**Run it for a decomposition** only after `msw-judged-decomposition`: that skill saves the assessment, runs the floor and binds both to the laid-out decomposition. The package shows that assessment's confidence and doubts, and the floor's result from `outputs/floor.json`, or says that the floor gave none.

**Wording:** the packages' text and order are the templates `design.md` and `decomposition.md` under `.mintswarm/pipelines/templates/packages/` of this checkout, with the shared blocks in `parts.md`; edit them to change the next package. The script writes the lines the plane reads: those down to the end of the binding list, and the Commands section `mintswarm-server approvals commands` prints, whose wording is the template `commands.md` under `.mintswarm/pipelines/templates/messages/` of this checkout, or the default built into the binary without one.

**When no package is posted:** a missing file fails before anything is published. A refused text, a template that does not render and a package the plane could not read exit 2, naming the file or the template. Fix it and run the skill again.

**Refusals:**

- `unsafe-verdict`: the decomposition's return for an unsafe verdict is still open (`.mintswarm/dogfood/github/README.md`, "Returned verdicts"); nothing was published.
- `digest-mismatch`: no assessment that `msw-judged-decomposition` took past its verdict check belongs to the laid-out decomposition, as after a revision; nothing was published. Run the assessment on it, then that skill.
- `not-a-package`: the posted comment is not the bee's, or does not open with the package's marker; or, with `record`, it is not on the issue.
- `fact-not-recorded`: the package stands, and only its request is missing.
- `no-job-dir`.

Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

**When only recording failed**, do not run the command above again, since it would post a second package. Run the script's `record` form with the printed URL; it posts and publishes nothing and writes no `msw-state`. It writes the same Status line only while `msw-state.py get` reads `awaiting approval`, which holds only before a decision, and otherwise prints that it leaves the Status line alone; running it again writes the same fact ids:

```
bash .claude/skills/msw-package-request/package-post.sh record ISSUE design|decomposition PACKAGE_URL
```

**Facts:** one `decision_requested` (`tool fact request --kind design_approval --stage design` or `--kind decomposition_approval --stage decompose`, with the comment's URL and GitHub's `created_at`) and the `wait_started` it opens. Right after the request, `package-request.sh` imports the journal into the plane's facts table (`mintswarm-server facts import`, `msw_facts_import`), so the plane's approvals find the request, its run and the judge's score there; a missing plane settings file or a failed import refuses `fact-not-recorded`. The judged decomposition path records its own request.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location.

This skill's directory owns `package-record.sh` (the decomposition's publishing and package, shared with msw-judged-decomposition) and `package-request.sh`.
