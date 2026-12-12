# Design approval while dogfooding

This directory describes how the session takes a design document to approval until the runner does it. Design issues run analyse, design, approval and decompose. Design documents are always approved by a human (N6), like decompositions, until a judged mode is designed with #113. No floor, assess or decision runs for a design, and `pipeline.plan.approval.mode` does not apply to it.

## Steps

After the design stage (`.mintswarm/stages/design.md`) returns a design, in this order:

1. **Publish the design** as an issue artifact on the design issue, through the publish helper `.mintswarm/dogfood/github/publish.sh --issue <issue> --result <design result record>` (see "Session procedure" in `.mintswarm/dogfood/github/README.md`, step 5), which names it by its kind and prints its binding line, and note the sha256 the binding line gives.
2. **Check the related list** before any package is posted: `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh related check --artefact <design path>`. It applies the plan and decomposition floors' rule: each `duplicate` or `contradicts` row of the design's `related` list needs a `must_decide` question naming its item. With exit 1, post no package: the design stage runs again, with the printed findings as a steer under "Decisions and notes" in the job's `issue.md` (with the line `<!-- mintswarm: steer -->`), and the revision goes through these steps from step 1. Exit 2 is handled as `needs_input` (step 7 of the Session procedure in `.mintswarm/dogfood/github/README.md`). With exit 0, go on.
3. **Post the approval package** (below) as one comment on the design issue, opening with the line `<!-- mintswarm: design approval package -->`, then `Design sha256: <sha256 from the design's binding line>` as its second line, then, from the third line with no blank line before it, the binding list with the `design` and `analysis` entries (item 1 below), and ending with the Commands section `mintswarm-server approvals commands design` prints, through `bot-gh.sh` (`-F body=@<file>`), with the full URLs GitHub returned (`html_url`).
4. **Assign the issue** as the keeper with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> assign --repo <repo> <issue> design`, run as Session procedure step 5 in `.mintswarm/dogfood/github/README.md` runs it. Then add the issue to the attention list with `mcp__mintswarm-session__attention_add` (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).
5. **Act on the maintainer's answer**, a comment whose first line is the command; each release below, under `approve`, `changes` and `reject`, is followed by removing the issue from the attention list with `mcp__mintswarm-session__attention_remove` (Session procedure, step 21), for the plane's releases once the plane-facts pass finds its record:
   - `approve`, which approves the design in the latest approval package; an approval of an earlier revision does not count. An `approve` adopts each open question's recommendation, unless the approval comment answers that question otherwise. The plane judges the command, reacts to it, posts the keeper's `design approved` record, whose `- Design sha256:` line names the package's sha256, and releases the issue (Session procedure, step 14, in `.mintswarm/dogfood/github/README.md`). A design the maintainer approves in the session is posted on the issue as their own `approve` comment (step 13 there) and judged the same way. Once the plane-facts pass finds the record and `msw-record-approval` has recorded its facts, place the published design artifact whose sha256 equals the record's at the decompose job's `.mintswarm/job/inputs/parent/design.md`. Before dispatching decompose, check that the placed file's sha256 equals the record's; if it does not, do not dispatch.
   - `changes`: release the issue with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> release --repo <repo> <issue> design`, run as Session procedure step 5 in `.mintswarm/dogfood/github/README.md` runs it, apply the comment as a steer under "Decisions and notes" in the job's `issue.md` (with the line `<!-- mintswarm: steer -->`, as in `.mintswarm/dogfood/plan-approval/README.md`), hand the job the previous design with the **Job inputs** step (`.mintswarm/dogfood/github/README.md`, Session procedure), on that design's result record, and run the design stage again. The revision goes through these steps from step 1.
   - `reject`: the plane posts the keeper's `design rejected` record and releases the issue; nothing more runs for it until the maintainer says otherwise.

## The approval package

One comment on the design issue, holding:

1. the design artifact's full URL and its sha256, which an `approve` must cite: the second line is `Design sha256: <sha256 from the design's binding line>`, and from the third line, with no blank line before it, the binding list follows, as "The approval package" in `.mintswarm/dogfood/plan-approval/README.md` lays it out: the `design` entry and the `analysis` entry, both approved, each the kind, sha256 and artefact number of the binding line the publish helper prints for it (the analysis's got by publishing its result record again, which reuses its round), and no `decision` entry, since no decision runs for a design;
2. the design's summary line and its goals;
3. the decisions it takes, binding and adopted from the analysis;
4. the glossary changes the approval commits, from the `glossary` key of the design's frontmatter: the terms added, changed and removed, each with its definition, or "No glossary changes.", as "Glossary changes in a package" in `.mintswarm/dogfood/plan-approval/README.md` describes;
5. its open questions, each with its recommendation, rendered from the design's frontmatter with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter render <design path> --key questions`;
6. its related list, each overlaps, depends_on, blocks, supersedes, duplicate and contradicts row with its evidence, or `None.`, rendered from the design's frontmatter with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter render <design path> --key related`;
7. for a revision, what changed and the change request it answers;
8. the analysis artifact's full URL and the statement that design approval is always human, with no floor, assess or decision;
9. the Commands section `mintswarm-server approvals commands design` prints, listing `approve`, `reject` and `help`.

## Records

Design artifacts, approval packages and the maintainer's answers live in issue comments and issue artifacts, never in the repository. `.mintswarm/job/` is not committed.
