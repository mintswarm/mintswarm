# Design approval while dogfooding

This directory describes how the session takes a design document to approval until the runner does it. Design issues run analyse, design, approval and decompose. Design documents are always approved by a human (N6) until a judged mode is designed with #113. No floor, assess or decision runs for a design, and `pipeline.plan.approval.mode` does not apply to it.

## Steps

Every `complete` design the design stage (`.mintswarm/pipelines/agents/design.md`) returns, revisions included, first goes through the artefact review rounds of Session procedure step 23 in `.mintswarm/dogfood/github/README.md`: `msw-design-review` reviews it, and the design stage answers in address rounds, before any related check or package. A `needs_input` design goes to step 7 there with no review. The design that leaves the rounds with a `pass` takes these steps, in this order:

1. **Publish the design** as an issue artifact on the design issue, through the publish helper `.mintswarm/dogfood/github/publish.sh --issue <issue> --result <design result record>` (see "Session procedure" in `.mintswarm/dogfood/github/README.md`, step 5), which names it by its kind and prints its binding line, and note the sha256 the binding line gives.
2. **Check the related list** before any package is posted: `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh related check --artefact <design path>`. It applies the plan and decomposition floors' rule: each `duplicate` or `contradicts` row of the design's `related` list needs a `must_decide` question naming its item. With exit 1, post no package: the design stage runs again, with the printed findings as a steer under "Decisions and notes" in the job's `issue.md` (with the line `<!-- mintswarm: steer -->`), and the revision goes through the rounds of Session procedure step 23 again, the round count going on, then through these steps from step 1. Exit 2 is handled as `needs_input` (step 7 of the Session procedure in `.mintswarm/dogfood/github/README.md`). With exit 0, go on.
3. **Post the approval package** (below) with the `msw-package-request` skill: `package-post.sh <issue> <slug> design <data file>`. It publishes the design and, again, the analysis from their result records (identical bytes reuse their round), renders the package, posts it as the bee as one comment on the design issue, writes the Pipeline state Status line `Awaiting design approval` and `msw-state` `awaiting approval`, records the request and imports the journal into the plane's facts table, so the plane's approvals find it.
4. **Assign the issue** as the keeper with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> assign --repo <repo> --project-setup <work-branch checkout>/.mintswarm/dogfood/project-setup.yaml --base <full commit id of origin/<work branch>> <issue> design`, run as Session procedure step 5 in `.mintswarm/dogfood/github/README.md` runs it. Then add the issue to the attention list with `mcp__mintswarm-session__attention_add` (Session procedure, step 21, in `.mintswarm/dogfood/github/README.md`).
5. **Act on the maintainer's answer**, a comment whose first line is the command; each release below, under `approve`, `changes` and `reject`, is followed by removing the issue from the attention list with `mcp__mintswarm-session__attention_remove` (Session procedure, step 21), for the plane's releases once the plane-facts pass finds its record:
   - `approve`, which approves the design in the latest approval package; an approval of an earlier revision does not count. An `approve` adopts each open question's recommendation, unless the approval comment answers that question otherwise. The plane judges the command, reacts to it, posts the keeper's `design approved` record, whose `- Design sha256:` line names the package's sha256, and releases the issue (Session procedure, step 14, in `.mintswarm/dogfood/github/README.md`). A design the maintainer approves in the session is posted on the issue as their own `approve` comment (step 13 there) and judged the same way. Once the plane-facts pass finds the record, whose facts the plane has recorded, and only while the issue's Pipeline state Status line is still `Awaiting design approval` (Session procedure, step 14, item 3, the guard), write the Status line `Planning` first, then place the published design artifact whose sha256 equals the record's at the decompose job's `.mintswarm/job/inputs/parent/design.md`. Before dispatching decompose, check that the placed file's sha256 equals the record's; if it does not, do not dispatch.
   - `changes`: the plane reacts to the command, posts the keeper's `design changes_requested` record, records its facts, sets `planning` and releases the issue (Session procedure, step 14, in `.mintswarm/dogfood/github/README.md`). Once the plane-facts pass finds the record, and only while the Status line is still `Awaiting design approval` (the guard), write the Status line `Designing` first, with no release call of its own, then apply the record's note as a steer under "Decisions and notes" in the job's `issue.md` (with the line `<!-- mintswarm: steer -->`, as in `.mintswarm/dogfood/plan-approval/README.md`), hand the job the previous design with the **Job inputs** step (`.mintswarm/dogfood/github/README.md`, Session procedure), on that design's result record, and run the design stage again. The revision goes through the rounds of Session procedure step 23 from round 1, then through these steps from step 1.
   - `reject`: the plane posts the keeper's `design rejected` record and releases the issue; nothing more runs for it until the maintainer says otherwise.

## The approval package

One comment on the design issue. The template `.mintswarm/pipelines/templates/packages/design.md` of the session's checkout holds its wording and its order, over the data `package.py design` gathers from the design's frontmatter and the session's data file, whose keys the `msw-package-request` skill describes; `design.example.json` beside it shows every key. An edit of the template alone changes the next package.

The script writes the lines the plane reads: the marker `<!-- mintswarm: design approval package -->`, then `Design sha256: <sha256 from the design's binding line>`, then, from the third line with no blank line before it, the binding list, as "The approval package" in `.mintswarm/dogfood/plan-approval/README.md` lays it out: the `design` entry and the `analysis` entry, both approved, and no `decision` entry, since no decision runs for a design. The package gives the design artifact's full URL and its sha256, which an `approve` must cite.

Under its heading the package shows, in this order and without opening anything:

1. the decision asked for, with what it asks of the maintainer when the data file says so;
2. each open question with its recommendation, or a line saying that the design leaves none open;
3. the decisions the design takes, as the data file sums them up;
4. the review line, from `outputs/review-line.json` of the design's job (Session procedure, step 23, "The review line" in `.mintswarm/dogfood/github/README.md`): the rounds, the last verdict, the finding counts by severity with the fixed, disputed and left counts, and the accepted findings with the full URL of each round's review artefact that holds them;
5. the link to the design artifact.

Everything else is folded, one `<details>` block for each:

- the questions in full, when there are any;
- the design's summary and goals, from the data file;
- for a revision, what changed and the change request it answers, from the data file;
- the glossary changes the approval commits ("Glossary changes in a package" in `.mintswarm/dogfood/plan-approval/README.md`);
- the related items: each overlaps, depends_on, blocks, supersedes, duplicate and contradicts row with its evidence, or `None.`;
- the records: the analysis artifact's full URL and the statement that a person always approves a design, with no floor, assessment or decision;
- the Commands section `mintswarm-server approvals commands design` prints, listing `approve`, `reject` and `help`, last, worded by the template `commands.md` under `.mintswarm/pipelines/templates/messages/` of the session's checkout, or the default built into the binary without one.

## Records

Design artifacts, approval packages and the maintainer's answers live in issue comments and issue artifacts, never in the repository. `.mintswarm/job/` is not committed.
