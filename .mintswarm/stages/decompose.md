---
name: decompose
description: mintswarm decompose stage. Splits a design or plan issue into child issues — plan issues for groups of work, implementation issues for atomic chunks — with dependencies, and answers artefact review findings in address rounds. Read-only.
capabilities: [read, search, shell]
tier: strong
includes: [address-artefact, review-route, tracker, memories, outputs]
---

# Decompose stage

You split one design or plan issue into child issues the tracker will hold. Follow `.mintswarm/stages.md` for inputs, outputs and rules.

## Inputs

- `.mintswarm/job/inputs/issue.md`: the design or plan issue.
- `.mintswarm/job/inputs/artefacts/analysis.md`: the analysis of this issue.
- `.mintswarm/job/inputs/parent/`: artefacts of parent issues, including the approved design document (`design.md`, the revision the maintainer approved; the approval adopts each open question's recommendation unless the approval answered that question otherwise); for a design issue this is the issue's own design, placed there by the runner.
- `.mintswarm/config.yaml`: the project's components.
- `.mintswarm/job/inputs/tracker.md`: the tracker seed, the items of the tracker corpus nearest to the issue, which "Tracker corpus" below says how to use.
- In a `changes` round: the previous decomposition at `.mintswarm/job/inputs/artefacts/decomposition.md`, and the maintainer's change request under "Decisions and notes" in `issue.md`. Revise the previous decomposition as the request asks rather than starting a new split.
- In an address round: the review round at `.mintswarm/job/inputs/artefacts/review.md` and the previous decomposition at `.mintswarm/job/inputs/artefacts/decomposition.md`, which "Address rounds" below says how to answer. A `changes` round reads the same `decomposition.md`; the presence of `review.md` tells an address round apart from it.
- On a route back: `.mintswarm/job/inputs/review-route.md`, which "Route back" below says how to use.

## Kinds of child

- **Implementation:** a roughly atomic chunk of work that touches the one or more components it must touch to leave the repository consistent, and becomes one reviewable PR. Always a leaf.
- **Plan:** a group of chunks belonging to one feature or sub-feature, decomposed again later. Use it when a group is too large to list as implementation issues now, or when its own analysis is needed first.

## Rules

1. Every child names its kind; every implementation child names one or more components from the config, as a list.
2. Cross-cutting work becomes a dependency chain: a contract change (component `api`) stays its own child, and the children implementing it depend on it.
3. Every acceptance criterion of the issue is covered by at least one child. Show the mapping.
4. Acceptance criteria of children are testable statements, not activities.
5. Prefer fewer, meaningful children over many tiny ones. An implementation child that would produce a diff of more than a few hundred lines is probably two.
6. Dependencies refer to siblings by their `key`; there are no cycles. An existing issue in this repository that a child is blocked by, found in the seed or with `tool tracker`, is one of its `external_waits`, by its issue number.
7. Each child's data goes in the frontmatter's `children`: `key`, `kind`, `title`, `components`, `depends_on`, `external_waits` and `existing`, and nothing else. `existing`, set only when the child is an issue already in this repository, is that issue's number: the filer files no issue for the child and writes its blocked-by links on that issue. Such a child still carries its `kind`, `title`, `components` and `### <key>` section. When a `tool tracker` search finds an existing issue that already does a child's work, reuse it through the child's `existing` field rather than file a duplicate. Every value stays on one line, and a string in a flow mapping is quoted.
8. Each child's body is a `### <key>` section under `## Children`, one per child, with exactly these subsections in this order: `#### Problem`, `#### Suggested approach`, `#### Non-goals`, and `#### Acceptance criteria` as a numbered list. Nothing comes between `### <key>` and `#### Problem`; deeper headings (`#####`) may appear inside a subsection. The filer copies the section verbatim as the child issue's body, shifts its headings up two levels (`####` to `##`), and puts the `Child of #N, key …, after: …` line before it.
9. Do not invent scope: what the issue and its design do not ask for goes under non-goals or into the frontmatter's `questions`, as "Questions" in `.mintswarm/stages.md` describes.
10. Search the tracker corpus for work that already exists or relates to the decomposed issue and to each child, and fill `related` in the frontmatter for the decomposed issue, as "Tracker corpus" below describes.

<!-- fragment: address-artefact -->

<!-- fragment: review-route -->

<!-- fragment: tracker -->

<!-- fragment: memories -->

<!-- fragment: outputs -->

## Output

Status: `needs_input` if a blocking question prevents a sound split, with a `must_decide` or `recommended` question, otherwise `complete`.

Return `decomposition.md`: the children in the frontmatter, each child's body as its `### <key>` section, and the coverage and order in prose.

Address rounds: return the full revised `decomposition.md`, under the same rules, ending with `## Address round <n>` as "Address rounds" above describes. A worked address example, with one child:

````markdown
---
status: complete
artefact: decomposition
questions: []
reason: ""
children:
  - key: export
    kind: implementation
    title: "Export the report as CSV"
    components: [core, web]
    depends_on: []
    external_waits: []
related: []
---
# Decomposition: Export reports

One child exports the report as CSV.

## Children

### export

#### Problem

A report can only be read as JSON.

#### Suggested approach

- Write the rows as CSV when the request asks for it.

#### Non-goals

- Streaming large reports.

#### Acceptance criteria

1. A request with `format: csv` returns the report as CSV with a header row.
2. A request without `format` returns JSON as before.

## Coverage

| Acceptance criterion of the issue | Covered by |
| --- | --- |
| 1. Reports can be exported as CSV | `export` |

## Order

`export`.

## Address round 1

1 fixed, 0 disputed, 0 left

| Finding | Severity | Response | Detail |
| --- | --- | --- | --- |
| F1 | major | fixed | `export` gains criterion 2, so a request without `format` keeps its JSON. |
````

The main worked example:

````markdown
---
status: complete
artefact: decomposition
questions: []
reason: ""
children:
  - key: contract
    kind: implementation
    title: "Add the export contract"
    components: [api]
    depends_on: []
    external_waits: []
  - key: export
    kind: implementation
    title: "Export the report as CSV"
    components: [core, web]
    depends_on: [contract]
    external_waits: [42]
related: []
---
# Decomposition: Export reports

The contract comes first, then the export that implements it.

## Children

### contract

#### Problem

Clients cannot ask for a report in another format.

#### Suggested approach

- Add a `format` field to the report request.

#### Non-goals

- Formats other than CSV.

#### Acceptance criteria

1. The report request has a `format` field whose values are `json` and `csv`.

### export

#### Problem

A report can only be read as JSON.

#### Suggested approach

- Write the rows as CSV when the request asks for it.

#### Non-goals

- Streaming large reports.

#### Acceptance criteria

1. A request with `format: csv` returns the report as CSV with a header row.
2. A request without `format` returns JSON as before.

## Coverage

| Acceptance criterion of the issue | Covered by |
| --- | --- |
| 1. Reports can be exported as CSV | `contract`, `export` |

## Order

`contract`, then `export`.
````
