---
name: msw-landing-pre
description: "Prepare a mintswarm landing: collect the landing facts and ancestor decisions, run the landing floor through runner-at-base.sh and lay out the landing stage's inputs. Use once review passes and the last round is kept."
allowed-tools: Bash(bash .claude/skills/msw-landing-pre/landing-pre.sh *)
---

# msw-landing-pre

Run:

```
bash .claude/skills/msw-landing-pre/landing-pre.sh ISSUE SLUG
```

Steps 2 and 3 of the landing sequence in the docstring of `.mintswarm/dogfood/landing/decision.py`: writes `inputs/diff.patch` and `inputs/vcs.json` at the merge base; takes the approver and the approval time from the latest keeper `plan approved` record; runs `tool landing-facts fetch`, with a bee token that reads the PR, and `tool landing-facts assemble` through `runner-at-base.sh`; exits 3, a wait and not a refusal, while a check in the assembled facts is still running (a check run with no conclusion or a pending commit status), the facts leaving out keeper check runs outside `tracker.actions.merge.required_checks`; reads the ancestor decisions; runs the landing floor as `tool landing-floor` through `runner-at-base.sh`; lays out the kept rounds, the earlier returns (`inputs/returns/`) and the approved plan; and records the head in `.mintswarm/job/landing-head`. Then run the landing stage and msw-landing-post.

**Keeper check:** once the plan approval is found, `mintswarm/landing` is set to `in_progress` on the candidate head, titled `Landing: assessing`, also on a run that then waits with exit 3. A post that fails prints `check not posted: …` and the skill goes on.

**Open return:** while the implement stage has not answered a landing return, made for an unsafe safety verdict or a steer verdict of `not_followed`, it refuses `unsafe-verdict` with the return's number, before it posts the check, removes `landing.md` or runs the floor (`.mintswarm/dogfood/github/README.md`, "Returned verdicts").

**Steers:** the facts hold the text of each steer given or edited after the plan's approval, for the judge's steer verdicts. Right before it assembles them, the skill removes `outputs/landing.md`, so a run that stops or waits after that leaves no document whose judge read other text.

**Experimental exemption:** right before the landing floor it holds the diff to the approved plan. When every path of that plan lies in a folder of `pipeline.experimental_folders`, read at the base the plan's approval read (`subject.base.commit` of `outputs/decision.json`, else the diff's base), and a path of the diff does not, it refuses `plan-exemption-lost`: revise the plan to name the outside files, then take it through its review rounds, its floor and the ordinary approval, and run this skill again.

**Parent's text:** the ancestor decisions judge the parent's title and body by intake trust, as `msw-new-job` does ([Intake trust](../../../docs/architecture/project-trackers.md#intake-trust), "The text"). When someone who is not a trusted actor edited them since a trusted actor took them in, `tool ancestor-decisions assemble` refuses `issue-text-not-accepted`, naming the parent, the editor and the time, before the landing floor runs; when GitHub does not show an event after the parent was created, it refuses the same, naming the parent and the remedy. A trusted actor reads the text as it stands, then removes the parent's trusted label and sets it again, or sets one on a parent that has none; then run this skill again.

**Refusals:** `unsafe-verdict`, `no-plan-approval`, `no-job-dir`, `pr-not-found`, `plan-exemption-lost`, `issue-text-not-accepted`. Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. A failed or interrupted run is resumed by invoking the skill again.
