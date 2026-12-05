# Design approval while dogfooding

This directory describes how the session takes a design document to approval until the runner does it. Design issues run analyse, design, approval and decompose. Design documents are always approved by a human (N6), like decompositions, until a judged mode is designed with #113. No floor, assess or decision runs for a design, and `pipeline.plan.approval.mode` does not apply to it.

## Steps

After the design stage (`.mintswarm/stages/design.md`) returns a design, in this order:

1. **Publish the design** as an issue artifact on the design issue, through `tool artefact publish` (see "Session procedure" in `.mintswarm/dogfood/github/README.md`, step 5), and note the sha256 of the published document.
2. **Post the approval package** (below) as one comment on the design issue, opening with the line `<!-- mintswarm: design approval package -->` and ending with the output of `.mintswarm/dogfood/github/watch-plan-approvals.py --commands design`, through `bot-gh.sh` (`-F body=@<file>`), with the full URLs GitHub returned (`html_url`).
3. **Assign the issue** with `.mintswarm/dogfood/github/assign-approvers.py assign <issue> plan --base <base commit>`. The script has no `design` reason yet, so design approvals use `plan` until it gains one.
4. **Act on the maintainer's answer**, a comment whose first line is the command:
   - `approve`, which must cite the sha256 of the current design; an approval of an earlier revision does not count. An `approve` adopts each open question's recommendation, unless the approval comment answers that question otherwise. Post a `design approved` record on the issue as the keeper, with `mintswarm-server comment`, run as Session procedure step 5 in `.mintswarm/dogfood/github/README.md` runs it (`--body-file <file>`, without `--marker`), laid out as Session procedure step 14 in `.mintswarm/dogfood/github/README.md` lays out the approval record, with the `- Design sha256:` line naming the cited sha256; a design the maintainer approves in the session gets the same record. Release the issue with `assign-approvers.py release <issue> plan`, and place the published design artifact whose sha256 equals the one the `approve` cited at the decompose job's `.mintswarm/job/inputs/parent/design.md`. Before dispatching decompose, check that the placed file's sha256 equals the cited one; if it does not, do not dispatch.
   - `changes`: release the issue, apply the comment as a steer under "Decisions and notes" in the job's `issue.md` (with the line `<!-- mintswarm: steer -->`, as in `.mintswarm/dogfood/plan-approval/README.md`), hand the job the previous design with the **Job inputs** step (`.mintswarm/dogfood/github/README.md`, Session procedure), on that design's result record, and run the design stage again. The revision goes through these steps from step 1.
   - `reject`: release the issue; nothing more runs for it until the maintainer says otherwise.

## The approval package

One comment on the design issue, holding:

1. the design artifact's full URL and its sha256, which an `approve` must cite;
2. the design's summary line and its goals;
3. the decisions it takes, binding and adopted from the analysis;
4. the glossary changes the approval commits, from the design's `## Glossary` section: the terms added, changed and removed, each with its definition, or "No glossary changes.", as "Glossary changes in a package" in `.mintswarm/dogfood/plan-approval/README.md` describes;
5. its open questions, each with its recommendation, rendered from the design's frontmatter with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter render <design path> --key questions`;
6. for a revision, what changed and the change request it answers;
7. the analysis artifact's full URL and the statement that design approval is always human, with no floor, assess or decision;
8. the Commands section, listing `approve`, `changes`, `reject` and `/help`.

## Records

Design artifacts, approval packages and the maintainer's answers live in issue comments and issue artifacts, never in the repository. `.mintswarm/job/` is not committed.
