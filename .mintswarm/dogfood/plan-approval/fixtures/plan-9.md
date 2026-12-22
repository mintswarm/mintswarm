---
status: "complete"
artefact: "plan"
questions: []
reason: ""
footprint:
  files:
    - ".mintswarm/dogfood/render-agents.py"
    - ".mintswarm/dogfood/save-output.py"
    - ".mintswarm/stages.md"
    - ".mintswarm/pipelines/agents/analyse.md"
    - ".mintswarm/pipelines/agents/decompose.md"
    - ".mintswarm/pipelines/agents/plan.md"
    - ".mintswarm/pipelines/agents/review.md"
    - ".mintswarm/pipelines/agents/gates.md"
    - ".mintswarm/pipelines/agents/implement.md"
    - ".claude/agents/msw-analyse.md"
    - ".claude/agents/msw-decompose.md"
    - ".claude/agents/msw-plan.md"
    - ".claude/agents/msw-review.md"
    - ".claude/agents/msw-gates.md"
    - ".claude/agents/msw-implement.md"
    - ".mintswarm/pipelines/agents/README.md"
  new_files:
    - ".mintswarm/dogfood/save-output.py"
  estimated_lines: 342
  production_lines: 342
  new_dependencies: []
  external_steps: []
  gate_changes:
    - "agents-drift: its script render-agents.py changes"
  overridden_assumptions: []
size:
  value: "L"
  reasons:
    - "Historic plan, sized at its lines floor."
glossary:
  terms: []
  remove: []
---
# Plan: Stage agents return their output documents as text

Fixture modelled on the plan of #9 (component `agents`), for selftest.py.

## Approach

Derived from the approved plan of #9, merged as e867c3f, component `agents`. `files` follows the plan's Steps, checked against the merged commit: 16 files, one of them new (`save-output.py`). `estimated_lines` is 342, the `git show --numstat --no-renames e867c3f` total. `gate_changes` names `agents-drift`, whose script `render-agents.py` changes. No external steps: the agent reload after merge is a check, not a step the change needs.

## Steps

1. **Renderer** — files: `.mintswarm/dogfood/render-agents.py`.
2. **Save script** — files: `.mintswarm/dogfood/save-output.py` (new).
3. **Convention** — files: `.mintswarm/stages.md`.
4. **Stage definitions** — files: `.mintswarm/pipelines/agents/analyse.md`, `.mintswarm/pipelines/agents/decompose.md`, `.mintswarm/pipelines/agents/plan.md`, `.mintswarm/pipelines/agents/review.md`, `.mintswarm/pipelines/agents/gates.md`, `.mintswarm/pipelines/agents/implement.md`, and the regenerated `.claude/agents/msw-analyse.md`, `.claude/agents/msw-decompose.md`, `.claude/agents/msw-plan.md`, `.claude/agents/msw-review.md`, `.claude/agents/msw-gates.md`, `.claude/agents/msw-implement.md`.
5. **Vocabulary and README** — files: `.mintswarm/pipelines/agents/README.md`.
