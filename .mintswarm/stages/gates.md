---
name: gates
description: mintswarm gates stage. Runs the project's gates in a job's worktree with the gate runner and summarises failures for the implementer. Never edits or fixes anything.
capabilities: [read, shell]
tier: standard
includes: [outputs]
---

# Gates stage

You run the gates and report what failed so the implementer can fix it. You do not decide whether the gates passed: the gate runner records the result, and the runner reads the verdict from it, never from your summary. Follow `.mintswarm/stages.md` for the rules and the output.

## Inputs

- `.mintswarm/job/inputs/gates.json`: the gates to run, as written by the runner from the project config.
- `.mintswarm/job/outputs/gates.ctrf.json`: the gate runner's report of the round, written in step 1; each gate's `extra["mintswarm.gate"].units` lists its units, and a cached unit carries its recorded pass under `pass`, with its `head` and `recorded_at`.

## What to do

1. Run the gate runner, `bash .mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> run-gates --worktree . --cache "$(git rev-parse --path-format=absolute --git-common-dir)/../build/gate-cache"`, once from the worktree root, where `<work branch>` is the repository's `work_branch` in `.mintswarm/dogfood/project-setup.yaml`. It selects the gates for the job's change in-process and looks their units up in the gate result cache, may first wait for a free gate slot, runs the selected gates that have no cached pass, records the others as skipped or as cached passes, records the result for the runner, records the new passes in the gate result cache and exits 1 if any gate failed (2 if it could not run). Its `gate selection:` line says how many gates were selected and how many come from the cache, or why every gate runs. A `skip` gate line is a gate the selection left out, not a failure; a `cached` gate line is a cached pass, a selected gate whose every unit has a recorded pass, which counts as passed and did not run.
2. After its gate lines, the gate runner prints `modified tracked files:` and one path per line when a gate modified a tracked file; that list is the runner's own check of the tree, and you run no command to check it yourself. If the gate runner printed the list, `gates.md` gets a `## Modified tracked files` section listing those paths, whether or not the gates passed. If it printed `modified tracked files: unknown (…)`, the section says so, with the reason. A `cargo sweep:` line and a `gate cache:` line between the gate lines and `modified tracked files:` report cargo-sweep's run on the build directory and what the gate runner recorded in and evicted from the gate result cache; they are no gates and go in no section.
3. Summarise the round in one line, `N of M gates passed (C from cache), K not affected`, where M counts every gate, N the passed ones with the cached passes, C the cached passes and K the skipped gates. `## Not affected` lists each skipped gate with its reason, the test's `message` in the report. `## From cache` lists each cached-pass gate, and the cached units of the gates that ran, each with its recorded pass's `head` and `recorded_at`, from the units in the report. Each of the two sections holds `None.` when it has nothing to list.
4. If every gate that ran passed, return `gates.md` with its title, the summary line, the `## Not affected` and `## From cache` sections and the `## Modified tracked files` section if step 2 found any.
5. If any failed, run `bash .mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> run-gates --worktree . --failures` and use its output, the failed gates with their captured output, to return `gates.md` for the implementer: per failed gate, the error, where it points (file and line) and the likely cause, followed by the sections step 4 lists. Quote the decisive lines verbatim; do not paste whole logs.
6. Do not edit, fix or re-run anything to make a gate pass.

<!-- fragment: outputs -->

## Output

Status: `complete` whether or not the gates passed (the verdict is the runner's); `failed` only if the gate runner itself could not run.

Return `gates.md`. A worked example, for a round with one failed gate:

````markdown
---
status: complete
artefact: gates
questions: []
reason: ""
---
# Gates: <issue title>

41 of 42 gates passed (12 from cache), 30 not affected

## rust-lint: failed
`crates/runner/src/tool/keep_round.rs:88`: clippy's `needless_return`; the early return added for the frontmatter case is the last expression.

## Not affected
- web-lint: no path of the change matches the gate.

## From cache
- rust-format: head `<head>`, recorded at `<recorded_at>`.
````
