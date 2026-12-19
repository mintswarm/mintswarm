# Landing while dogfooding

This directory stands in for the control plane's landing: the landing facts (`collect-facts.py`), the deterministic landing floor (`floor.py`), the landing stage's judgement (`judgement.py`, which reads the document `.mintswarm/stages/landing.md` asks for) and the decision that combines them (`decision.py`). The session runs the `mintswarm-runner` tools that port them, `landing-facts`, `landing-floor` and `landing-decision`, through `runner-at-base.sh` on a PR once review passes; the scripts are kept as the Python stand-ins. Each script's docstring is the authority on its inputs, rules and outputs; `decision.py`'s gives the full landing sequence. The `*-selftest.py` scripts beside them test them offline.

## The modes

`pipeline.landing.mode` at the base decides which of the steps below run and who decides:

| Mode | Landing floor and landing stage | Who decides | What is posted |
| --- | --- | --- | --- |
| `human` | not run | a person, always | the ready-for-review comment |
| `shadow` | run | a person, always | the landing record as a shadow record, with the decision `judged` would have made |
| `judged` | run | the landing decision's `effective`, `auto` when the floor is clean, there is no hard trigger and the confidence is at least `min_confidence`; otherwise a person | the landing record |
| `dangerously-auto` | the floor runs, the landing stage does not | `auto` when the floor is clean; otherwise a person | the landing record, stating the mode |

Under landing `human` no landing floor, landing stage or landing decision runs: `runner-at-base.sh landing-floor --worktree .` and `runner-at-base.sh landing-decision --worktree .` exit 2 under it. The change goes straight to ready for review, and its package record is the ready-for-review comment of step 4 of the session procedure in `.mintswarm/dogfood/github/README.md`, posted as the PR is marked ready, which states the plan and landing modes. Under `dangerously-auto` the session skips the landing stage and runs `runner-at-base.sh landing-decision --worktree .` without `--landing` and `--landing-model`, which it refuses then; its record's judgement layer is `not-run`. The old names `always` and `never` are refused, with the name that replaced each; `landing-floor` prints a `warning:` line for each mode key set to `dangerously-auto`. Whatever the mode, the landing decision never acts yet (see "PR approval").

## The landing sequence

**Collect the facts.** After the round is kept with `runner-at-base.sh keep-round --worktree . review N --head SHA --rounds DIR --no-address` (see "Running a ported tool" in the [dogfood README](../README.md)), the session runs `git fetch origin <work branch>` and then `runner-at-base.sh landing-facts --worktree . fetch` through the work-branch checkout, as step 17 of the [GitHub README](../github/README.md) runs `ancestor-decisions fetch`, with a bee token in `MSW_TOKEN`. It reads the PR from GitHub and saves its pages under `.mintswarm/job/landing/responses`: A kept round's review and address documents open with their frontmatter, which holds the round's findings and responses, and carry their titles, `# Review round N:` and `# Address round N:`, on the first line after it; `landing-facts assemble` refuses a review or address document without one. A merge triage is kept as the next review round with `runner-at-base.sh keep-round --worktree . review N --head SHA --rounds DIR --merge-triage`, which keeps `merge-triage.md` alone, titled `# Merge triage round N:` after its frontmatter; `landing-facts assemble` reads its `verdict`, `clean` as `pass` and `investigate` as `changes_required`, and refuses a round that holds it beside `review.md` or `address.md`.

```
MSW_TOKEN="$(<work-branch checkout>/.mintswarm/dogfood/github/mint-token.sh token '{"pull_requests":"read","issues":"read","checks":"read","statuses":"read","metadata":"read"}')" \
  bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> \
  landing-facts --worktree . fetch --repo <repo> --pr N --issue N --head SHA
```

Then `runner-at-base.sh landing-facts --worktree . assemble` writes `.mintswarm/job/inputs/landing/facts.json`: the checks on the head, the kept gate and review rounds, the steers, the pending re-requested reviews and the plan's approval, with its decision record when one is given. Right after it, `tool ancestor-decisions fetch` then `assemble`, run through the work-branch checkout's `runner-at-base.sh --head origin/<work branch>` as step 17 of the [GitHub README](../github/README.md) runs them, write `.mintswarm/job/inputs/ancestors.md`: the maintainer decisions and steers recorded on the issue's ancestors, which the landing stage reads to judge a criterion as the nearest decision rereads it.

**Run the floor.** The session runs `runner-at-base.sh --head origin/<work branch> landing-floor --worktree .` in the worktree, with the plan, the components, the base, the head and the facts. It checks the change against its approved plan, with git alone, and needs no base-ref copy of `.mintswarm/dogfood/`. It writes `.mintswarm/job/outputs/landing-floor.json`; a hit sends the change to a human unless the judged policy waives its rule, or the change lies wholly in the experimental folders of `pipeline.experimental_folders` and the rule is not `checks`, `review`, `steers` or `review-requests`. `pipeline.landing.waived_floor_rules` waives `undeclared-files`, `undeclared-new-files`, `require-human-paths`, `require-human-components` and `protected` for a judged landing (`mintswarm-server tool land --judged`), so a widening or a path is recorded and by itself sends nothing to a person; the landing decision below reads no waivers. Whatever the floor says, the keeper refuses a judged landing of a change to a file on its protected list, `pipeline.landing.protected_paths`. A diff over a line limit, floor(`estimated_lines` × `lines_factor`) in total or floor(`production_lines` × `lines_factor`) in production lines, is recorded under the verdict's `evidence` and is not a hit: the landing judge states it as a fact, never as a doubt.

**Run the landing stage.** The landing stage rates the change's auto-approval confidence in a named band, against the approved plan, from the issue, the plan, the diff, the facts and the kept rounds, never from the implementer's reasoning or the floor's verdict. Its confidence rests on plan compliance, passed reviews and care.

**Decide.** The session runs `runner-at-base.sh --head origin/<work branch> landing-decision --worktree .` in the worktree, which needs no base-ref copy of `.mintswarm/dogfood/`. It combines the floor's verdict with the stage's judgement under `pipeline.landing.mode` at the base, writes `.mintswarm/job/outputs/landing.json` and prints the landing record that the session posts on the PR.

**Record the verdict.** When the judgement in `landing.json` is usable, the session runs `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json msw-state.py verdict set <PR> pr <band> --base <base commit>` (`.mintswarm/dogfood/github/`) as the keeper, as Session procedure step 5 there says, with the judgement's band. The PR then carries exactly one `msw-verdict:<band>` label, which replaces any earlier one in one write; PRs have no issue fields, so this is always a label. An unusable judgement records nothing.

## When the require-human and protected rules hit

`require-human-paths`, `require-human-components` and `protected` hit only on what the approved plan did not cover. A judged landing waives all three. A changed path is covered when all of these hold:

- **The plan was approved by a human.** The facts' `approval.approver` is a login by `collect-facts.py`'s pattern (`[A-Za-z0-9-]+`, optionally followed by `[bot]`) that does not end in `[bot]`, and `approval.decision` holds the plan approval's decision record, whose `record.tool` is `mintswarm-approval-decision`, whose `record.approval` is `plan`, whose `record.decision` is `human` and whose `record.subject.plan.sha256` is the sha256 of the plan given to the floor. The record is what ties the approval to this plan, so `runner-at-base.sh landing-facts --worktree . assemble` must be given `--decision`. A missing or malformed approval, an approver that is no such login, a missing or malformed decision record, a record of another tool or whose approval is not `plan`, a decision `auto` or any other value, and a record for another plan all count as no human approval: the rules hit, and the input is still usable.
- **The footprint declares the exact path,** in `files` or as a new dependency's `manifest`, compared exactly, as `undeclared-files` compares it. An unusable footprint declares nothing.
- **The path is not a single entry standing in for a protected directory.** A symlink or gitlink at `.github/workflows`, or at a directory above a protected target, always hits `protected`: a footprint lists files, never directories.
- **A gate path has its own `gate_changes` entry.** When the path is `.mintswarm/config.yaml` or a word of a `pipeline.gates.run` command at the base, some `gate_changes` entry, stripped and compared case-insensitively, starts with the path followed by `:`. An entry that names the path in any other form covers nothing.

A covered path gives no reason in any of the three rules. Each of the issue's components that is in `require_human.components` gives its own reason, and stops hitting only when the plan was approved by a human, the footprint is usable and every changed path in that component is covered; each component is tested on its own paths. Every other match keeps its own per-path reason, and the rule adds why the path is not covered: a declared gate path without its entry, or a plan not approved by a human. `undeclared-files`, `undeclared-new-files`, `size` and the facts rules do not change with the approval.

The approver comes from the session, which passes it to `runner-at-base.sh landing-facts --worktree . assemble`, and is trusted by convention like the rest of the facts. Under a future `judged` mode, the protected targets would rest on that convention too.

A plan approved under plan mode `human` has no decision record: no decision runs under it. So under landing `shadow`, `judged` or `dangerously-auto`, a path it covered still hits `require-human-paths`, `require-human-components` or `protected`, with the reason that the plan was not approved by a human, and the landing decision answers `human`; a judged landing waives the hit. Under landing `human` these paths get no floor hit, because no landing floor runs; the PR still waits for a code owner's approval, as in every mode, because the landing decision never acts.

## PR approval

PR approval stays with a human in every mode. Nothing merges on the landing decision yet: its record's `acts` is always false, and the maintainer approves the PR and the bot merges it as before.
