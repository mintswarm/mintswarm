# Stage definitions

The harness-neutral source of every mintswarm stage agent: capabilities, model tier and instructions, one file per stage.

## What is here

- `<stage>.md` is the definition of one stage, the source of truth for its agent: `analyse`, `design`, `design-review`, `decompose`, `decomposition-review`, `plan`, `plan-review`, `assess`, `assess-decomposition`, `implement`, `gates`, `merge-triage`, `review` and `landing`.
- `.mintswarm/pipelines/fragments/<name>.md` is a fragment: a section several stages share, written once and spliced into each stage that includes it.
- `.mintswarm/pipelines/fragments/outputs.md` states the reply contract; every stage includes it.
- `.mintswarm/pipelines/fragments/memories.md` says when a stage agent with the job tools saves and recalls memories; the stages that read the code include it: `analyse`, `design`, `design-review`, `decompose`, `decomposition-review`, `plan`, `plan-review`, `implement` and `review`.
- A `.md` here with no frontmatter, such as `triage.md`, is a pack agent fragment, not a stage; the renderers skip it.
- `.mintswarm/stages.md` is different: it holds the rules every stage follows, and the definitions refer to it.
- `.claude/agents/msw-<stage>.md` is generated from these files by `mintswarm-runner tool render-agents --worktree .`; its header still names `.mintswarm/dogfood/render-agents.py` as the generator. Never edit it by hand.
- `.claude/agents/msw-job-<job id>--<step>.md` is a git-ignored per-job agent, which `mintswarm-runner tool job-agent` writes under its `--worktree` directory for one job and step; `render-agents` and its check leave it alone, so a stage name may not start with `job-`.

## Format

A definition is Markdown with frontmatter:

```markdown
---
name: plan
description: mintswarm plan stage. Turns one implementation issue into ordered steps, …
capabilities: [read, search, shell]
tier: strong
includes: [glossary, outputs]
---
<instructions>
```

The frontmatter is a subset of YAML:

- The file starts with a `---` line; the frontmatter ends at the next `---` line.
- Each line is `key: value`, split at the first `: `. The value is taken literally: no quoting, no multi-line values. The renderer writes `description` as a double-quoted YAML scalar, escaping `\` and `"`, so any text is safe there; it rejects the characters YAML does not allow (control characters other than tab, and U+FFFE, U+FFFF) and line and paragraph separators (U+2028, U+2029).
- `capabilities` and `includes` are lists: comma-separated in `[ ]`. `capabilities` must not be empty; `includes` may be. In every other key, `[ ]` is literal text.
- Blank lines and lines starting with `#` are ignored.
- The keys are `name`, `description`, `capabilities` and `tier`, all required, and `includes`, optional; no others are allowed. `name` equals the file name without `.md`.

The body is everything after the closing `---` line. It is the stage's instructions and is copied to every harness byte for byte, with its fragments spliced in.

Every definition includes the `outputs` fragment, which states the reply contract of "Returning the output" in `.mintswarm/stages.md`, and ends with one worked example: a bare `markdown` fence, never inside another fence, holding a document that opens with valid frontmatter. It is the last `markdown` fence of the definition, and `save-output-selftest` saves it with both savers.

## Fragments

A fragment is `.mintswarm/pipelines/fragments/<name>.md`: plain Markdown with no frontmatter, its name lower-case letters, digits and `-`. A stage takes the fragments its `includes` lists, and the renderer inlines each, so the rendered agent is self-contained:

- at the marker line `<!-- fragment: <name> -->` in the body, which the fragment replaces, when the body has one;
- otherwise after the end of the body, in `includes` order, each after a blank line.

The fragment's trailing line ends are dropped and one newline ends it. Write the fragment's headings for the place it lands, usually a `##` section. These are source errors: an `includes` entry with no `.mintswarm/pipelines/fragments/<name>.md`, a fragment included twice, a marker for a fragment that `includes` does not list or a second marker for the same fragment, a fragment with frontmatter or not in UTF-8, and a fragment file that no stage includes. The runner applies the same rules and splices the same bytes: `crates/config/src/stage_definition.rs` checks `includes`, and `crates/runner/src/harness/render.rs` splices.

## Capabilities

| Capability | Meaning | Claude Code tools | Codex (planned) |
| --- | --- | --- | --- |
| `read` | read files in the worktree | `Read` | known-safe read commands |
| `search` | search file names and contents | `Grep`, `Glob` | known-safe search commands |
| `shell` | run shell commands | `Bash` | every command |
| `edit` | edit and create files in the repository | `Edit`, `Write` | `apply_patch` file changes |

The Codex column is planned with [#1871](https://github.com/mintswarm/mintswarm/issues/1871). On Codex, `read` and `search` are always in effect. [`docs/architecture/permissions.md`](../../docs/architecture/permissions.md#agent-capabilities) describes both harnesses.

Several capabilities can give the same tool; the renderer lists each tool once, in the order `Read, Grep, Glob, Bash, Edit, Write`.

## Tiers

| Tier | Meaning | Claude model |
| --- | --- | --- |
| `strong` | the most capable model, for stages that reason over the issue and the code | `opus` |
| `standard` | a balanced model, for stages that mostly run tools and summarise | `sonnet` |
| `light` | a small, fast model, for mechanical stages | `haiku` |

## Limits

- `shell` and `edit` are coarse. On Claude, `Bash` can run anything and `Write` can write anywhere. "Read-only" and "returns its document, writes no report files" are instructions in `.mintswarm/stages.md`, enforced by the runner's checks and the sandbox, not by the tool list.
- Other harnesses may express capabilities as sandbox modes rather than per-tool lists, so a capability says what a stage needs, not which tool it gets.
- Only Claude has a mapping in the runner. The Codex one is planned.

## Model

In `.mintswarm/config.yaml`, `pipeline.<stage>.agent` over `pipeline.agent`, key by key, chooses the model at run time and wins over the tier. The tier is the stage's default, and `.claude/agents/` is rendered with it.

## Changing a stage

1. Edit `.mintswarm/pipelines/agents/<stage>.md`, or the fragment in `.mintswarm/pipelines/fragments/`.
2. Run `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh render-agents --worktree .` from the worktree root.
3. Commit both the source and the regenerated `.claude/agents/msw-<stage>.md`, every stage that includes the fragment.

The `agents-drift` gate runs `render-agents.py --check`, which fails when the generated files differ from the sources, are missing or have no source, and on any source error. `mintswarm-runner tool render-agents --worktree . --check` reports the same drift, and the `sync-check` gate keeps the committed agents equal to the Rust rendering. `.mintswarm/dogfood/render-agents-selftest.py` tests the Python renderer on fixture trees; `github/selftest.sh` runs it. The Rust tests of `tool render-agents` run under the `rust-test` gate.

The `sync-check` gate also expects one `data fence <path> <info string>` line for each `json` or `yaml` fence in a stage, fragment or agent, those inside `markdown` fences included. A change that removes or adds such a fence edits those lines in the gate's expected list in `.mintswarm/config.yaml`, for both the stage or fragment and each agent it renders into.

## Target system

Repositories need no harness files. The runner's harness adapter builds each session from the stage template: the appended system prompt for Claude, the opening section of the prompt for Codex. `.claude/agents/` exists only while Claude Code is our runner.

Stages return their documents as text in the final reply. While dogfooding, `.mintswarm/dogfood/save-output.py` saves them; in the target system the harness adapter hands them to the job (`put_artefact`).
