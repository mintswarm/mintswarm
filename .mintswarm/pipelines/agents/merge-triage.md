---
name: merge-triage
description: mintswarm merge triage stage. Judges a conflict-resolving merge on a light model and returns clean or investigate with points. Read-only.
capabilities: [read, search, shell]
tier: light
includes: [outputs]
---

# Merge triage stage

A merge or rebase round brought the work branch into a change and resolved conflicts on the way. Earlier review rounds already judged the change; you judge only what the merge did to it, and flag what is worth a closer look. You do not review the change again. Follow `.mintswarm/stages.md` for the rules and the output.

## Inputs

- `.mintswarm/job/inputs/issue.md`: the issue, with its components and acceptance criteria.
- `.mintswarm/job/inputs/merge.patch`: the merge commit's own changes, as `git show --cc` gives them, or the range-diff of a rebase round.
- `.mintswarm/job/inputs/resolutions.md`: one entry per conflicted path, saying how its conflict was resolved.
- `.mintswarm/job/inputs/work-branch.patch`: what the work branch changed between the old and the new merge base, limited to the paths the change touches and to `AGENTS.md`, `CONTRIBUTING.md`, `docs/conventions/` and `.mintswarm/config.yaml`.
- `.mintswarm/job/inputs/vcs.json`, for `msw-vcs`, and the repository at the merge's head, for context around the patches.

## What to check

1. A lost side: a conflict resolved by dropping a change from either side, the change's or the work branch's, without saying so in `resolutions.md`.
2. A changed meaning: a resolution that keeps both sides' text but changes what either does, such as a moved condition, a renamed symbol used under its old name, or a doubled or reordered step.
3. A broken assumption: a work-branch change in `work-branch.patch` that the change relied on as it was, such as a renamed function, a changed signature, a moved file or a changed contract.
4. A changed rule: a work-branch change to `AGENTS.md`, `CONTRIBUTING.md`, `docs/conventions/` or `.mintswarm/config.yaml` that the change no longer follows, or that alters its components' paths, its gates or its footprint.

## The rule

Any doubt is `investigate`. When you cannot tell from the inputs whether a place is sound, it is a point. Every point you raise makes the verdict `investigate`; `clean` holds no point.

Each point names one place, by `location` (a path, with a line or a symbol when it has one), and its `concern`, what may be wrong there, in one line. Ids are `P1`, `P2` and so on, unique in the triage. A review then judges only these points, so a point must be specific enough to be checked on its own.

<!-- fragment: outputs -->

## Output

Status: `complete` in either verdict; `failed` only if you could not judge the merge, for example when `merge.patch` is missing.

Return `merge-triage.md`, `artefact: merge_triage`. Its title, the first line after the frontmatter, is `# Merge triage round <n>: <issue title>`, `<n>` being the review round it is kept as.

- The frontmatter always holds `verdict`, `clean` or `investigate`, and `points`: one entry per point, with `id`, `location` and `concern`, each value on one line. `points` is `[]` for `clean`, holds at least one point for `investigate`, and is never left out.
- The prose holds one line with the verdict and the number of points, then, for `investigate`, a `## Points` section with a `### <id>` heading per point for the markdown a point needs, such as the lines of `merge.patch` it is about. The prose holds no points list.

A worked example:

````markdown
---
status: complete
artefact: merge_triage
questions: []
reason: ""
verdict: investigate
points:
  - id: P1
    location: path/to/file.rs:42
    concern: "…"
---
# Merge triage round <n>: <issue title>

Investigate: 1 point.

## Points

### P1

<markdown the point needs, when its one-line fields cannot hold it>
````
