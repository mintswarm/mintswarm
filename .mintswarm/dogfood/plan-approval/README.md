# Plan approval while dogfooding

This directory stands in for the control plane's plan approval: the deterministic floor and the decision that combines it with the assess stage's judgement, `mintswarm-runner tool plan-floor` and `tool plan-decision`, the ports of `floor.py` and `decision.py`. Until the control plane exists, the session runs the two tools by hand for every implementation plan, as described here, through `runner-at-base.sh` of the work-branch checkout with `--head origin/<work branch>`; the Python scripts are no longer run (`../README.md`, "Lockstep with Rust"). `mintswarm-runner tool size`, the port of `size.py`, reads the size an analysis's frontmatter or a plan states (see Sizes below); its Rust tests check it under the `rust-test` gate. `selftest.py` tests the three scripts offline; run it with `python3 -I .mintswarm/dogfood/plan-approval/selftest.py`. It runs as the `plan-approval-selftest` gate; under `MSW_IMPL=rust` it runs as the `plan-approval-selftest-rust` gate against `mintswarm-runner tool plan-floor` and `tool plan-decision` only, while its `size.py` cases stay on Python.

The mode is `pipeline.plan.approval.mode` in `.mintswarm/config.yaml` at the job's base commit, never the worktree's copy:

| Mode | Floor and assessment | Who decides | What is posted |
| --- | --- | --- | --- |
| `human` | not run | a person, always | the approval package |
| `shadow` | run | a person, always | the approval package and the shadow record: the decision `judged` would have made |
| `judged` | run | approved without a human when the floor is clean, the assessment names no hard trigger, its confidence is at least `min_confidence` and assess ran on the configured harness and model; otherwise a person | the auto-approval comment, or the approval package with the assessment |
| `dangerously-auto` | the floor runs, the assessment does not | approved without a human when the floor is clean; otherwise a person | the auto-approval comment stating the mode, or the approval package with the floor's record |

In `shadow` the maintainer's own decisions become the comparison for the threshold review. The old names `always` and `never` are refused as unusable input, with the name that replaced each (`human`, `dangerously-auto`). `dangerously-auto` takes the assessment out, so it is loud: `tool plan-floor` and `tool plan-decision` print a `warning:` line on stderr for `pipeline.plan.approval.mode` and for `pipeline.landing.mode` when either is set to it, and the record and the comment it approves with state the mode.

The threshold is `pipeline.plan.approval.min_confidence` at the same base commit: an integer from 90 to 100, 90 when absent. `tool plan-floor` and `tool plan-decision` reject any other value as unusable input. Like the rest of the config, it is changed only through a reviewed PR.

`pipeline.non_production` at the same base commit lists the globs of paths whose lines are not production lines (tests, fixtures, lockfiles and generated files); when it is absent the floor uses its own generic defaults. The footprint's `production_lines` leave out those paths and comment-only lines, by the rule in `crates/rules/src/landing_floor/comments.rs`, and the landing floor checks the diff's production lines, counted by the same rule with the same globs, against them. No rule of the plan floor limits a plan's size, or the components and paths it may touch: the floor judges each declared package by its screen (see "The plan's dependency screen").

Every hit of the floor counts, in the judged plan check (`msw-judged-plan`) too: a plan with external steps (`external-steps`), for example, is left to a person. The one hit that check settles is a blocking question a keeper Q&A record answers. A footprint file on the protected list, `pipeline.landing.protected_paths`, and a gate change each need the assess judge's safe safety verdict and never by themselves send a plan to a person. A gate change is a `gate_changes` entry, or, with or without an entry, a declared path that is `.mintswarm/config.yaml` or that a `pipeline.gates.run` command at the job base names.

**Experimental exemption.** A plan whose every footprint path, the manifests of its new dependencies included, lies in a folder of `pipeline.experimental_folders` at the job base needs no person's approval. The judged plan check then ignores the assessment and every floor rule but `footprint`, `external-steps` and `blocking-questions`, so a low confidence, a hard trigger or a first-of-kind hit sends nothing to a person. An unanswered blocking question, an external step and a `duplicate` or `contradicts` row still do. A protected path keeps its safety verdict, the one part of the assessment that still counts. When the diff later leaves the folders, the landing preparation refuses `plan-exemption-lost`, and the plan is revised and approved by the ordinary rules.

Assess rates each plan by an auto-approval confidence from 0 to 100 in one of five named bands, defined in `.mintswarm/pipelines/agents/assess.md`: `blocked` (Blocked, 0, an unusable hard trigger), `uncertain` (Uncertain, 1 to 49), `needs-review` (Needs review, 50 to 79), `likely-safe` (Likely safe, 80 to 94) and `safe` (Safe, 95 to 100). An authority trigger (`not-revertible`, `credentials`, `weakens-safeguard`, `undeclared-high`) keeps the band and the confidence the judge gives and only sends the plan to the maintainer, so no plan that lists one is approved without a human, except under the experimental exemption above and for a waived trigger (`credentials`, `not-revertible` or `weakens-safeguard`) with a safe safety verdict. It returns them in one envelope in the assessment's frontmatter, under `envelope`, with the hard triggers of both kinds, the decisive reason and its doubts; a frontmatter or an envelope that breaks the stage's rules makes the judgement unusable, so a human decides. The assessment gives its safety verdicts under `safety_verdicts`, beside the envelope: `safe` or `unsafe` on each protected path, each gate change and each waived trigger.

Which steps below run depends on the mode:

- `shadow` and `judged`: every step. Both layers run, so a disagreement between them, or with the maintainer, is always visible.
- `human`: steps 3 to 8 and 10 are skipped. No floor, assessment or decision runs: `tool plan-floor` and `tool plan-decision` exit 2 under it (`mode human: the floor does not run`). The plan goes to the maintainer with the approval package (see "The approval package" for its shape under `human`). `msw-save-output plan-floor` runs the dependency screen alone there, and `plan-package.sh` takes an empty ASSESSMENT.
- `dangerously-auto`: steps 4 to 6 and 10 are skipped, and step 7 runs without `--assessment`, `--assessment-artefact`, `--repo`, `--harness` and `--model`, which it refuses under this mode; its record's judgement layer is `not-run`, and the decision is `auto` exactly on a usable clean floor.

The TL;DR (step 1), the assess job's layout (step 2), the dependency screen, the size and step 9 run in every mode.

## Steps

Every `complete` plan the plan stage returns, `--widened` revisions included, first goes through the artefact review rounds of Session procedure step 23 in `.mintswarm/dogfood/github/README.md`: `msw-plan-review` reviews it, and the plan stage answers in address rounds, before any floor, assessment or package. A `needs_input` plan goes to step 7 there with no review. The plan that leaves the rounds with a `pass` gets its dependency screen and the plan floor's first run from `msw-save-output plan-floor`, before `msw-plan-package` or `msw-judged-plan` runs. Both scripts return a plan with an unsafe safety verdict to the plan stage, whatever its confidence or its floor, so the order in which they run does not matter ("Returned verdicts" in `.mintswarm/dogfood/github/README.md`). Then, in this order:

1. **Post the TL;DR.** Once the plan artifact is published, post one comment on the implementation issue through `bot-gh.sh` (`-F body=@<file>`). This is done in every mode and for every plan that leaves the review rounds, revisions included; a revision published during the rounds gets no TL;DR comment. The comment holds a heading line naming the plan's TL;DR, the section's bullets unchanged, and the full `html_url` GitHub returned for the plan artifact. `msw-plan-package` and `msw-judged-plan` post it: `package.py tldr` checks the bullets, and the template `.mintswarm/pipelines/templates/packages/tldr.md` words the comment around them. The section is the lines after the plan's first `## TL;DR` line up to the next line starting with `## `. It is usable only when all of these hold (rule 11 of `.mintswarm/pipelines/agents/plan.md`):
   - the `## TL;DR` line comes right after the title and summary line, before any other `## ` heading;
   - ignoring blank lines, it has three to six lines, and each starts with `- `; anything else, such as prose, an indented continuation line, a nested bullet, a heading or a fence line, makes it unusable, and nothing is dropped or repaired;
   - every line has an even number of backticks, none doubled or after a backslash, which pair up into inline code spans;
   - outside those code spans, no line holds `@`, `<`, `>`, `$`, `](`, `][`, `]:`, a backslash before a punctuation character, an HTML entity, a bare GitHub reference (`#` followed by a digit, `owner/repo#N`, `GH-` followed by a digit) or a run of 40 hexadecimal characters; text inside a code span is exempt from these checks;
   - no line holds a URL (`://` or `www.`), inside a code span or not.

   Otherwise the comment says instead that the plan has no usable TL;DR and links only the plan artifact; the plan's text is then not posted.
2. **Lay out the assess job.** Hand it the plan and its analysis with the **Job inputs** step (`.mintswarm/dogfood/github/README.md`, Session procedure), on the result records of the plan and the analysis, which lays out each document with its record beside it. Beside them go `.mintswarm/job/inputs/issue.md` and `.mintswarm/job/inputs/ancestors.md`, which `tool ancestor-decisions assemble` writes, and `.mintswarm/job/inputs/tracker.md`, `tracker-seed.md` and `tracker-calls.jsonl`, which step 20 of that Session procedure writes: the assessment's own tracker seed, and the plan stage's seed and served-results log, and `.mintswarm/job/inputs/returns/`, the plan's earlier returns, which the skills lay out when there are any. Nothing else goes under `inputs/`: no parent artefacts, no floor verdict, no planner transcript.
3. **Run the floor** in that job's worktree, on the plan laid out there, the job's issue document and analysis, and the plan's screen record, with `--base` at the job's base commit:

   ```
   bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> plan-floor --worktree . \
     --plan .mintswarm/job/inputs/artefacts/plan.md --components <components> --base <base commit> \
     --issue-document .mintswarm/job/inputs/issue.md --analysis .mintswarm/job/inputs/artefacts/analysis.md \
     --screen .mintswarm/job/outputs/screen.json
   ```

   `<components>` is the issue's components, comma-separated in the issue's order with no spaces, for example `domain,agents`. It writes `.mintswarm/job/outputs/floor.json`. Besides the footprint, it checks for blocking questions in the analysis and the plan, for a Verification table that does not quote the issue's acceptance criteria, and for the first job of its kind (a component of the issue that no earlier commit on the base has in its scope: each component needs a commit scoped `(<component>)` or with it in a comma-separated scope such as `(domain,agents)`). It reads `analysis.result.json` and `plan.result.json` beside the two documents. With a record, every `must_decide` or `recommended` question in it is a hit; without one, every such question in the document's frontmatter header is, and a document with neither a record nor a frontmatter, or with a frontmatter that cannot be read, is a hit too. The prose is never read for questions. A blocking question stops being a hit only when the analysis is rerun with the answer applied to the issue.
4. **Run assess** (`msw-assess`) in a fresh subagent that receives only `issue.md`, `analysis.md`, `plan.md`, `ancestors.md` and the tracker inputs, `tracker.md`, `tracker-seed.md` and `tracker-calls.jsonl`, with `inputs/returns/` when there is one, and reads the glossary in its worktree and `.mintswarm/config.yaml`, for the protected paths, the waived hard triggers and the gate commands, at the job's base: no summary of the plan stage, no floor verdict, no other context. Run it on the model `pipeline.assess.agent` names in the base config, which differs from the plan stage's model.
5. **Save the assessment** from the subagent's reply with `mintswarm-runner tool save-output --round n`, through `runner-at-base.sh --head origin/<work branch> save-output`, to `.mintswarm/job/outputs/assessment.md`, n being the stage round: 1 for the plan's first assessment and one more for each re-run.
6. **Publish the assessment as the plan's `assessment` artifact** on the implementation issue, from its result record through the publish helper `.mintswarm/dogfood/github/publish.sh` (see "Session procedure" in `.mintswarm/dogfood/github/README.md`, step 5), which names it by its kind. This is done on every plan that is assessed, under `shadow` and `judged`, for traceability.
7. **Run the decision** with the same plan file, issue document, analysis and screen record, the assessment, the number of the assessment's artefact (the third field of the binding line the publish helper printed in step 6), the repository, the same base, and the harness and model assess actually ran on:

   ```
   bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> plan-decision --worktree . \
     --issue <number> --components <components> --plan .mintswarm/job/inputs/artefacts/plan.md \
     --issue-document .mintswarm/job/inputs/issue.md --analysis .mintswarm/job/inputs/artefacts/analysis.md \
     --assessment .mintswarm/job/outputs/assessment.md \
     --assessment-artefact <number> --repo <owner/name> --base <base commit> --harness <harness> --model <model> \
     --screen .mintswarm/job/outputs/screen.json
   ```

   Under `dangerously-auto` leave out `--assessment`, `--assessment-artefact`, `--repo`, `--harness` and `--model`. It reads the result records beside the analysis and the plan as the floor does, and recomputes the floor's rules with them, so a record changed after the floor ran makes the floor layer unusable. It writes `.mintswarm/job/outputs/decision.json` (version 5: the threshold, the assessment artefact's number, and the judgement's confidence, band, hard triggers, doubts and reason, or a `not-run` judgement with no artefact under `dangerously-auto`) and exits 0 for `auto` and 1 for `human`. The screen record is bound in `floor.json` and not copied into `decision.json`. For `auto` it prints the auto-approval comment to stdout, and in `shadow` mode the shadow-record comment; otherwise stdout is empty. Both comments link the assessment by the URL rendered from the repository, the issue and the artefact's number. Both comments carry one `Package` row per declared package with its screen results. The auto-approval comment also lists the glossary changes the approval commits, read against the glossary at the base commit from the same object store (see "Glossary changes in a package"). Keep stdout in a file for the comment.
8. **Publish `decision.json` as an issue artifact** on the same issue, in every mode that runs the decision, for traceability.
9. **Record the decision in the session's plan artifact**: the mode, the decision and `judged_decision`, the floor result, the band and confidence against `min_confidence`, any hard triggers, the reason, and links to the assessment and decision artifacts, each where it ran; under `human`, the mode alone.
10. **Record the verdict** on the issue, under `shadow` and `judged`, when the judgement in `decision.json` is usable: `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json msw-state.py verdict set <issue> plan <band> --base <base commit>` (`.mintswarm/dogfood/github/`), run as the keeper as Session procedure step 5 there says, with the judgement's band. It sets the issue's `msw-plan` field, or its one `msw-plan:<band>` label, as `tracker.plan_verdict` at the base chooses, and writes nothing when the band is already set. Run it again after every re-assessment, so the issue carries the latest band. An unusable judgement records nothing. Session procedure step 16 in `.mintswarm/dogfood/github/README.md` covers an older base and an id that does not resolve.

## Sizes

The analyse stage states a size under `size` in the analysis frontmatter (`.mintswarm/pipelines/agents/analyse.md`), and the plan stage under `size` in the plan frontmatter, beside its `footprint` (rule 12 of `.mintswarm/pipelines/agents/plan.md`). `tool size` reads either, run through `runner-at-base.sh` as [Running a ported tool](../README.md#running-a-ported-tool) describes:

- After every analyse job, of any kind, the session saves the analysis in one sequence:
  1. `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh size analysis <analysis>`, from the analyse job's worktree. Exit 0 prints `size: <value>`, the frontmatter `size`. Exit 1 means the frontmatter is not usable or holds no size: the analysis is unusable, and the analyse stage reruns. Exit 2 stops the job until the cause is fixed. A merge base that predates `tool size` exits 2 on the unknown subcommand: run `git fetch origin <work branch>` and pass `--head "$(git rev-parse origin/<work branch>)"` to `runner-at-base.sh`, before `size`, so that the tool is built from the work branch instead. The same holds for a merge base that predates the frontmatter size: when the analysis opens with a frontmatter that holds `size` but `size analysis` exits 1 at the merge base, whose tool still reads a `## Size` section, rerun it with `--head "$(git rev-parse origin/<work branch>)"` after `git fetch origin <work branch>`;
  2. when the analysis frontmatter holds `short_title`, `python3 -I .mintswarm/dogfood/github/msw-state.py short-title read <analysis>`, which prints `short title: <name>`. Exit 1 makes the analysis unusable, and the analyse stage reruns; exit 2 stops the job;
  3. publish the analysis from its result record through the publish helper;
  4. straight after publishing, under the same condition as step 2 and before `mintswarm-server reclassify split`, `field short-title set "<name>" --issue <issue> --base <base commit> --repo <repository>`, `<repository>` being what `.mintswarm/dogfood/project-setup.py repository` prints, with the token and the `runner-at-base.sh` call that [step 12](../github/README.md#session-procedure) of the github README defines for the write, and `<name>` only the name from step 2's `short title: <name>` line. It writes the name to the issue's `msw-short-title` field, or label, only when the issue holds none. A base that predates `tracker.short_title` in `.mintswarm/config.yaml` exits 2: run `git fetch origin <work branch>` and pass `--base "$(git rev-parse origin/<work branch>)"` instead. An exit 1 that names `fields resolve` is reported to the operator, and the job goes on.

  See [Short titles](../github/README.md#short-titles) for the field and the display rule.
- For every plan that goes to the maintainer, the session runs `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh size plan .mintswarm/job/inputs/artefacts/plan.md` from the assess job's worktree. It prints the frontmatter `size`, raised to the lines floor of the footprint's `production_lines` when the judged size is below it, with the line `size raised from <judged> to <floor> by planned lines`. Exit 2 means the plan's frontmatter is not usable or holds no footprint or size, and the plan is unusable. A merge base that predates `tool size` exits 2 on the unknown subcommand: run `git fetch origin <work branch>` and pass `--head "$(git rev-parse origin/<work branch>)"` to `runner-at-base.sh`, before `size`, so that the tool is built from the work branch instead. The same holds for a merge base that predates the plan frontmatter: when the plan opens with a frontmatter that holds `footprint` and `size` but `size plan` exits 2 at the merge base, whose tool still reads `## Footprint` and `## Size` sections, rerun it with `--head "$(git rev-parse origin/<work branch>)"` after `git fetch origin <work branch>`. The assessment judges whether the size fits the plan.

## The plan's dependency screen

For every plan that leaves the review rounds, revisions included and in every mode, the session screens the packages the plan declares, right after laying out the assess job (step 2) and before the floor (step 3). It runs `mintswarm-runner tool screen plan` at the root of the assess job's worktree, through the work-branch checkout's helper ([Running a ported tool](../README.md#running-a-ported-tool)):

```
bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh screen plan \
  --plan .mintswarm/job/inputs/artefacts/plan.md --root . --out .mintswarm/job/outputs/screen.json
```

A merge base that predates `tool screen plan` exits 2 on the refused mode: run `git fetch origin <work branch>` and pass `--head "$(git rev-parse origin/<work branch>)"` to `runner-at-base.sh`, before `screen`, so that the tool is built from the work branch instead.

It runs with network access to `crates.io`, `index.crates.io`, `registry.npmjs.org` and `api.osv.dev` only and no registry or other credential in its environment. The tool reaches only those four hosts, over HTTPS with its own certificate roots, and runs no program. It reads the `new_dependencies` of the `footprint` in the plan's frontmatter in-process (an empty or absent list gives a record with no packages), parses the lockfile nearest above each manifest in-process, and writes the versioned screen record to the assess job's `.mintswarm/job/outputs/screen.json`, which, like `floor.json`, is not committed. A package it cannot screen in full is recorded as `unscreened` with its reason, never as clean, and the tool still exits 0. An exit of 2 (bad arguments, a `--root` that is not a directory, an unreadable plan, a frontmatter that is not usable or holds no footprint, or a record it cannot write) means there is no usable record: the session stops the plan's approval until the cause is fixed and the screen reruns. Nothing in the assess job's `inputs/` gets the record.

The record goes to the floor (step 3) and the decision (step 7) as `--screen`. The floor binds it by sha256 in `floor.json`, and the decision counts the verdict only when it was made with the same record. The floor's `dependency-screen` rule is a hit when a declared package has a disqualifier in the record (a known advisory for the version, a yanked or deprecated version, or a likely typosquat), is `unscreened`, or is missing from the record, when the record lists a package the footprint does not declare, when the record is not usable, and when packages are declared and no record is given. Nothing else in the record, such as the size, the dependencies, the author or the establishment, is a hit by itself; the maintainer reads it in the approval package. A plan that declares no packages is clean on the rule with no record or with a usable one. An unusable record is a hit even then: the screen exits 2 when it cannot write a record, so an unusable one was corrupted, replaced or written by another version of the screen, which a human looks at before the plan goes ahead.

## Outcomes

- **Exit 2 or no record** counts as `human`. Exit 0 counts as `auto` only together with a `decision.json` whose `decision` is `auto`.
- **`shadow`:** post the shadow-record comment that `tool plan-decision` printed on the issue, through `bot-gh.sh` (`-F body=@<file>`), unchanged except for one line the session appends with the URLs the publish helper's binding lines give for the plan, `assessment` and `decision` artifacts. Never write the body by hand: the script sets model and session text (the reason, the doubts, the harness, model, artifact, paths and ref) on one line, without backticks, at most 600 characters, marked `… (truncated)` when cut, in code spans, so mentions, links and Markdown in it do nothing. The body carries what shadow records 1 to 3 carried by hand:
  - the plan: its path, sha256 and the footprint in brief;
  - assess: the stage, the harness and model, whether they are as configured, the band's name and the confidence (for example `Likely safe · 92`), followed by "requires the maintainer" and the authority triggers listed, with the threshold, the decisive reason, the unusable hard triggers, one row per doubt and the artifact;
  - the floor: the base commit, `--base`, the result, the exit code, and the hit and clean rules;
  - the would-be decision, `judged_decision`, and the decision;
  - the maintainer decision, pending.

  The plan then goes to the maintainer as before, with the approval package below; once it is posted, the session assigns the issue as the keeper with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> assign --repo <repo> --project-setup <work-branch checkout>/.mintswarm/dogfood/project-setup.yaml --base <full commit id of origin/<work branch>> <issue> plan`, run as Session procedure step 5 in `.mintswarm/dogfood/github/README.md` runs it. It then adds the issue to the attention list with `mcp__mintswarm-session__attention_add` (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`). When the maintainer decides, the plane records that decision beside the judgement ("Approval from the tracker"), in the shadow-record comment and in the plan's `decision` artifact, never in the plan artifact: approved or rejected, whether it agrees with `judged_decision`, and any observation for the threshold review, such as a rule that should have hit or a path that should require a human. In the decision artifact the decision is the record's last key, a `maintainer` object with `ruling` (`approved` or `rejected`), `approver` (the login), `time` (the command's RFC 3339 time), `agrees` (`true` or `false`) and `record` (the decision record's URL), and every other key of the record is kept.
- **`auto`:** post the printed comment on the issue with `mintswarm-server comment`, run as Session procedure step 5 in `.mintswarm/dogfood/github/README.md` runs it (`--body-file <file>`, without `--marker`), unchanged: it records the approval, so it is the keeper's. Implement then starts without the maintainer, and nobody is assigned, because nobody is waited on. The PR description of an auto-approved item says that the plan was auto-approved and why: the mode, the floor clean on every rule, the band and confidence against `min_confidence`, the reason and the doubts, and links to the assessment and decision artifacts; under `dangerously-auto`, that no assessment ran.
- **`human`** (under `human`, where no decision runs, under `shadow`, under `judged` with a hit, a hard trigger, a confidence below `min_confidence`, an unusable layer, or assess run on a harness or model other than the configured one, or under `dangerously-auto` with a hit or an unusable floor): the plan goes to the maintainer with the approval package; once it is posted, the session assigns the issue as the keeper with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> assign --repo <repo> --project-setup <work-branch checkout>/.mintswarm/dogfood/project-setup.yaml --base <full commit id of origin/<work branch>> <issue> plan`, run as Session procedure step 5 in `.mintswarm/dogfood/github/README.md` runs it. It then adds the issue to the attention list with `mcp__mintswarm-session__attention_add` (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).

## The approval package

For every plan that goes to the maintainer, the session posts the approval package as one comment on the implementation issue. The `msw-plan-package` skill writes and posts it in every mode: `package.py` gathers its data, and the template `.mintswarm/pipelines/templates/packages/plan.md` of the session's checkout, rendered with `tool template render --strict`, holds its wording and its order. An edit of the template alone changes the next package; `plan.example.json` beside it shows every key of the data, and `parts.md` holds the blocks it shares with the design and decomposition packages.

Under its heading the package shows, in this order and without opening anything:

1. the decision asked for: the text of the `Maintainer:` bullet of the plan's TL;DR after a fixed lead-in, or the lead-in alone, which asks to approve, change or reject the plan;
2. each open question with its recommendation, then each assumption as one line with the option taken;
3. the band and confidence with the reason, the hard triggers listed, if any, and each doubt's statement, or a line saying that no assessment ran or that it is not usable (a waived trigger with a safe verdict is listed too, since the package does not read the waivers);
4. the other TL;DR bullets, or a line saying that the plan has no usable TL;DR;
5. the review line, from `outputs/review-line.json` of the plan's job (Session procedure, step 23, "The review line"): the rounds, the last verdict, the finding counts by severity with the fixed, disputed and left counts, and the accepted findings with the full URL of each round's review artefact that holds them;
6. the link to the plan artifact.

Everything else is folded, one `<details>` block for each:

- the questions and assumptions in full, when there are any;
- the consequence and resolution of each doubt;
- the footprint: the files, the new ones marked, the line counts, the external steps, the gate changes and the overridden assumptions;
- the size the lines of `tool size plan` give, saying when the planned lines raised it, with the plan's reasons; when the tool exits 2, a line saying the size could not be read;
- the glossary changes the approval commits (see "Glossary changes in a package");
- the floor hits: each hit rule with its reasons, or clean;
- the dependency screen of every declared package, read from `screen.json`: the name and manifest, the version, the status and its reason, the disqualifiers with the advisory ids and the name a typosquat imitates, the direct and transitive dependencies, the publisher and whether it changed, and the age and number of releases; or a line saying that the plan declares no new package;
- the related items: each overlaps, depends_on, blocks, supersedes, duplicate and contradicts row with its evidence, or `None.`;
- the session's remark, when it gave one;
- the Mode line, which holds the mode and the decision with the links to the `decision` artifact and the shadow-record comment, and the links to the plan's `assessment` artifact and the TL;DR comment;
- the Commands section, last.

Code still writes every line the plane reads: the marker, the digest line and the binding list above the rendered text, the Mode line, which the template prints as it gets it on a line of its own, and the Commands section. Before the package is posted, `package.py check` reads it as the plane does: one Mode line, the script's own (none under `human`), and one binding list opener, on the third line. Text a model wrote is shown as plain text: the engine escapes HTML, and `package.py` puts a zero-width space into each mention, link, issue reference, commit id and Markdown escape. A path stands in a code fence and is shown as it is. The TL;DR bullets are printed as Markdown, so a TL;DR whose code spans are in doubt is not usable. A remark that could end a block early, hide the text after it or hold words Markdown does not show is refused, naming the line, as the skill describes. After a refused remark, a failed render or a failed check, no package is posted, nobody is assigned and the issue does not become `awaiting approval`.

Under `human` no floor, assessment or decision ran. `plan-package.sh` reads the mode at the job base, publishes the plan and, again, the analysis, posts the TL;DR comment and then the package, from the same template: the package leaves out the confidence, the doubts, the floor hits and the Mode line, and holds no link to an assessment, a decision or a shadow record.

The comment's first two lines are exactly these, the second naming the sha256 of the `plan.md` published as the plan artifact, as the plan's binding line gives it, so that an approval from the tracker can be bound to this package (see "Approval from the tracker"). The binding list follows from the third line, directly after the digest line with no blank line before it, and a blank line follows the list:

```
<!-- mintswarm: plan approval package -->
Plan sha256: <sha256 from the plan's binding line>
<!-- mintswarm: bindings
plan <sha256> <artefact number>
analysis <sha256> <artefact number>
decision <sha256> <artefact number>
-->
```

The binding list names every artefact the approval binds, one entry per artefact: its kind, sha256 and artefact number, each the first three fields of the binding line the publish helper (`.mintswarm/dogfood/github/publish.sh`) prints for it, without the URL. Every package holds:

- the `plan` artefact, approved; its sha256 is the one on the second line;
- the `analysis` artefact the plan rests on, approved, its binding line got by publishing its result record again, which reuses its round when the bytes are the same;
- the current round's `decision` artefact, evidence, when a decision ran; under `human` none ran and the list has no `decision` entry.

`plan-package.sh` writes the list, through `msw_render_package` in `.claude/skills/msw-new-job/common.sh`. The package reader, `command::bindings` in `crates/rules`, reads a package without a list as an empty list. It refuses a list with an unknown kind, a malformed sha256, a non-numeric artefact number, no entry of the package's own kind, a repeated entry, or a `plan` entry whose sha256 differs from the second line. It also refuses a third line that starts with the opener (`<!-- mintswarm: bindings`) but holds more, and an opener anywhere but the third line outside a code fence.

The comment ends with the Commands section `mintswarm-server approvals commands plan` prints (`render::commands` in `crates/rules`, the plane's own), which lists the commands valid on the issue while the plan waits, each in a code span. Its wording is the template `commands.md` under `.mintswarm/pipelines/templates/messages/` of the session's checkout, when that checkout holds one, and the default built into the binary otherwise (`docs/architecture/approvals.md`, "Templates").

The maintainer approves, asks for changes or rejects; nothing starts implement until they approve. The plane releases the issue on every decision it records. For a change request (the `changes` command) the plane reacts, posts the keeper's `plan changes_requested` record, sets `planning` and releases the issue. Once the plane-facts pass finds the record (Session procedure, step 14, in `.mintswarm/dogfood/github/README.md`), and only while the issue's Pipeline state Status line is still `Awaiting plan approval` (step 14, item 3, the guard), the session writes the Status line `Planning` first, with no release call of its own, then applies the record's note as a steer and runs the plan stage again, as before. Once the issue is released, the session removes it from the attention list with `mcp__mintswarm-session__attention_remove` (step 21 there): for the plane's release, once the plane-facts pass finds its record. A revised plan is assigned again when its approval package is posted, and so is a plan that a veto returns to awaiting plan approval.

### Glossary changes in a package

The plan approval package shows what its approval commits to the glossary: the changes under the `glossary` key of the plan's frontmatter ("Glossary changes" in `.mintswarm/pipelines/fragments/glossary.md`), read through `mintswarm-runner tool frontmatter show`, which the session proposes as a glossary PR once the plan is approved (Session procedure, step 18, in `.mintswarm/dogfood/github/README.md`), read against the glossary at the job's base commit. The design approval package shows a design's the same way. `package.py` gathers them, and the shared template `parts.md` words them in a folded `Glossary changes` block, in three groups, each left out when it is empty:

- **Adds:** each entry of `terms` whose term, ignoring case, no entry of the glossary has: the term, its kind and its definition;
- **Changes:** each other entry of `terms`: the term, its kind and its new definition, then the definition it replaces, and the aliases, `see`, `not` or `replaces` it gains or loses;
- **Removes:** each term of `remove`, with the definition the glossary has for it.

The block says so when the `glossary` key changes nothing, when its entries do not read, and when the glossary at the base commit is not usable. A plan or a design whose frontmatter does not read gets no package.

A plan approved without a human commits its glossary changes all the same, so the auto-approval comment `tool plan-decision` prints lists them in this shape too, after the Assessment row: a line naming the glossary changes this approval commits, then one `Adds`, `Changes` or `Removes` row per entry, the term, the definitions and the names in code spans. A Changes row also gives the old kind when it differs, and a Removes row says when the glossary has no such term. "No glossary changes." and the line saying the plan's frontmatter does not read stand alone, and so does a line saying the glossary at the base commit is unusable when it cannot be read: when it is both `.mintswarm/glossary.yaml` and files under `.mintswarm/glossary/`, or a file is not a glossary. The shadow-record comment lists none: in `shadow` mode the package does.

## Veto

A veto stops an auto-approved plan. It is either:

- an issue comment from an author in `tracker.ingest.trusted.authors` of the base config whose first line is `veto`; or
- the maintainer telling the session.

The session checks for one before implement starts, before it records implement as finished, and before it asks for PR approval.

- **Until implement finishes**, a veto cancels the job and returns the item to awaiting plan approval: the plan goes to the maintainer with the approval package, as for `human`.
- **After implement finishes**, a veto is a rejection at PR approval: the PR is not approved, and the item follows what the maintainer says there.

## Approval from the tracker

A trusted approver approves or rejects a plan on the issue itself, and the plane judges and records it (`mintswarm-server serve`; `docs/architecture/approvals.md`), in either of two ways:

- **The command:** an issue comment whose first command line is `approve` or `reject`, the commands of the package's Commands section. A command counts only when it stands alone on its own line, outside `>` quotes and code; only the first one in a comment counts, and the comment's other lines are a note that goes with the decision.
- **The label:** adding the `plan approved` label to the issue, in labels mode (`tracker.state.source: labels`). In field mode no label is a value, so only the command approves.

Either counts only when all of these hold:

- it comes from the issue's owner, the person the issue is assigned to while the plan waits (`mintswarm-server assign … plan`, which finds the owner as `assign-approvers.py` does): the issue's author, or the author of the nearest ancestor a person filed when a bot filed it, compared case-insensitively, and trusted only when GitHub reports write, maintain or admin access to the repository for them; an issue with no such person is unowned, and its command is trusted from any person GitHub reports write, maintain or admin access for, never a bot, while its wait is assigned to its root code owners; an owned issue whose owner has no write access has no trusted approver;
- that login is not a bot: it does not end in `[bot]` and its account type is not `Bot`;
- the issue's `msw-state` is `awaiting approval`;
- it was posted or set after the latest approval package, the latest comment by the bee App (`.mintswarm/dogfood/github/README.md`, Roles) that opens with `<!-- mintswarm: plan approval package -->`; a replan moves the issue to `planning` and posts a new package, so an earlier command never approves a later plan;
- a command was not edited after it was posted (its `updated_at` equals its `created_at`);
- it was created at or after `approvals.since` in the plane's config, the time the plane took approvals over from the session; an earlier one is left unanswered.

The plane reacts to each command it judges, posts the keeper's approval or rejection record, which repeats the package's binding list, answers a refused command with the reason or sets a refused label back, sets `msw-state`, releases the issue and writes the maintainer's line in the shadow record and the `decision` artefact. It answers `help` with the commands valid on the issue in its current state, and any other near miss once with a hint. A command counts once: after it is answered it is not judged again. Only the keeper's records and answers count; the approval packages stay the bee's. An approval given in the session is posted on the issue as the maintainer's own comment (Session procedure, step 13, in `.mintswarm/dogfood/github/README.md`) and judged the same way.

The plane records the decision (`docs/architecture/metrics.md`, "Who records what"): the `msw-plan-package` skill records the package as the plan's `decision_requested` and imports the journal into the plane's facts table; the plane's approvals record the person's `decision_taken`, its wait and the `state_changed` facts; the `msw-record-approval` skill, run once per keeper record by the plane-facts pass (Session procedure, step 14), records no fact and sets `implementing` while the value is still `plan approved`; and the `msw-judged-plan` skill records a judged approval's, by a delegated actor.

A change of mind after an approval has been recorded, from the tracker or in the session, goes through "Decisions while a job is in flight".

## Decisions while a job is in flight

A maintainer decision taken while a job is in flight, for example one that changes what a criterion asks, is not left only in a comment, because later stages read the job's inputs, not the comments:

1. Apply it to the issue it is recorded on, never to its children or other descendants: amend that issue's acceptance criteria or body, with a note that points to the decision. A descendant's stages read it from `.mintswarm/job/inputs/ancestors.md`, which `mintswarm-runner tool ancestor-decisions` gathers (Session procedure, step 17, in `.mintswarm/dogfood/github/README.md`).
2. The decision comment carries the line `<!-- mintswarm: steer -->` and is posted as the keeper, with the `steer` kind of the `msw-message` skill, `message.sh steer <issue> <data file>`, or `qa-record` when the decision answers a question (Session procedure step 5 in `.mintswarm/dogfood/github/README.md`); such a record goes on at once to step 25 of the Session procedure in the same file, which files the decisions it holds. Both keep the maintainer's words unchanged. The comment is the keeper's because a marker comment by the bee does not count as a decision.
3. Refresh the job's `.mintswarm/job/inputs/issue.md` from the issue, and rerun `tool ancestor-decisions fetch` and `assemble`, before the next stage runs.
4. If the plan was already through the floor, rerun the floor (step 3) and the decision (step 7) on the refreshed `issue.md`, with the same `screen.json`, or after a fresh screen: both bind the documents and the record they read, so a verdict from before the refresh, or from another record, no longer counts. A `floor.json` of version 1 or 2, from before the floor read the issue document and the analysis or the screen record, also counts as `human` until the floor reruns.
5. The decision resets the artefact review count: delete the review job's `.mintswarm/job/inputs/review-round.md` (Session procedure, step 23, in `.mintswarm/dogfood/github/README.md`), so the next revision of the plan, design or decomposition is reviewed again from round 1.

## The review job's mechanical check

When the approved plan has a `## Mechanical check` section (rule 10 of `.mintswarm/pipelines/agents/plan.md`), the session writes `.mintswarm/job/inputs/mechanical-check.md` in every review round's job:

- The first line is `Base: <commit>`, the commit the review job's `diff.patch` is made against (the merge base of the head with `origin/<work branch>` when the session writes the review inputs), followed by a blank line. This can differ from the job's plan-approval base, for example after a rebase before the first push; the check must compare against the same commit as `diff.patch`.
- Then comes the plan's section, from its `## Mechanical check` line up to, not including, the next `## ` heading outside a fenced block, copied unchanged.
- The section is taken from the plan the maintainer approved, or that was approved without a human, never from a later revision.

Nothing else from the plan goes into the review job. Without the section, the file is absent.

## The review job's dependency inputs

In every review round, the session runs `mintswarm-runner tool new-packages` from the worktree root, through the work-branch checkout's helper ([Running a ported tool](../README.md#running-a-ported-tool)): `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh new-packages --worktree . --base <diff.patch base> --head HEAD --out .mintswarm/job/inputs/dependencies`, with the same base as `diff.patch`. The tool reads `pipeline.review.dependencies` from that base's config, and writes `packages.json` only when the option is `agent` and the change touches a dependency file. It runs no program but git and never fetches. When it writes no file, the review job gets no dependency inputs. An exit other than 0 stops the round until the cause is fixed; the tool itself exits 2 on a bad argument, a ref that does not resolve, or a base config that is missing, lacks `pipeline.plan.approval` or that the runner's config loader refuses.

Right after it, in every round, the session runs `mintswarm-runner tool prefetch` from the worktree root, through the same helper: `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh prefetch --dir .mintswarm/job/inputs/dependencies`, with network access to `crates.io`, `index.crates.io`, `static.crates.io` and `registry.npmjs.org` only and no registry credential in its environment. The tool reaches only those four hosts, over HTTPS with its own certificate roots, and runs no program. It first removes the previous round's prefetch output (`prefetch.json`, `cargo/`, `npm/`); with no `packages.json` it prints `no packages.json` and writes nothing. Otherwise it writes each package's trimmed registry metadata and extracted manifest and build or install code beside `packages.json`, executing nothing from the package. A package it refuses or fails to fetch is recorded in `prefetch.json` with its reason, and the review rejects it as unverifiable. An exit other than 0 stops the round until the cause is fixed; the tool itself exits 2 only on a bad argument, a malformed `packages.json` or an output it cannot write.

Right after the prefetch, in every round, the session runs `mintswarm-runner tool screen review` from the worktree root, through the same helper: `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh screen review --dir .mintswarm/job/inputs/dependencies`, with network access to `api.osv.dev` only (the review mode makes no registry request) and no credential in its environment. The tool reaches only `api.osv.dev`, over HTTPS with its own certificate roots, and runs no program. It first removes the previous round's `screen.json`; with no `packages.json` it prints `no packages.json` and writes nothing. Otherwise it screens every package of `packages.json`, transitive ones included, at its locked version from the prefetched metadata and one batched advisory query, and writes `screen.json` beside `packages.json`, flagging each package with a disqualifier, one under an evidence threshold (a new package or version, a publisher change, low crates.io downloads, no repository link) or one it cannot screen. The review judges every flagged package. An exit other than 0 stops the round until the cause is fixed; the tool itself exits 2 only on a bad argument, a malformed `packages.json` or `prefetch.json`, a stale output it cannot remove or an output it cannot write.

## PR approval

PR approval stays with a human in every mode, including `dangerously-auto`. Plan approval only decides whether implement may start without the maintainer.

## Records

Shadow records, `assessment` artifacts and decision records live in issue comments and issue artifacts, never in the repository. `.mintswarm/job/` is not committed.
