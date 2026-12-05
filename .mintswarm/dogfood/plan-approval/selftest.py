#!/usr/bin/env python3
"""Offline self-test of floor.py, decision.py and size.py, the scripts of plan approval.

    selftest.py

Needs `git` and `yq` on PATH; nothing else, and no network. It works in a
temporary directory with its own HOME, no system or global git config and a
fixed identity, and runs `git init` on a throwaway repository with no
remote. Base configs are commits there: `real`, the checkout's
.mintswarm/config.yaml byte for byte, and variants of it, read with
`yq -o=json`, changed here and committed as JSON text at the same path.
The commit messages are the fixture history the first-of-kind rule reads:
`nodocs`, the real config with no `(docs)` commit before it, then empty
commits with seed subjects for `docs`, `agents`, `tooling`, `web`, `api`
(with `!`), and a multi-scope, a revert and a differently cased subject,
then the variants, and `feat(cli): ...` after the `base` tag. floor.py and
decision.py run as `sys.executable SCRIPT ...` with that repository as its
working directory, and plans, issue documents, analyses and assessments
written under `cases/`; their TMPDIR is an empty directory of the sandbox,
where the floors make their object stores. Unless a case says otherwise,
floor.py gets a generated issue document for the case's components, whose criteria the
plan's Verification table quotes and whose comments hold a decoy criteria
section, and an analysis with no questions, and no --screen.

MSW_IMPL picks the implementation under test. Unset or empty, the checks run
floor.py and decision.py; `rust`, they run `$MSW_RUST_BIN tool plan-floor` and
`$MSW_RUST_BIN tool plan-decision`, the mintswarm-runner binary, whose path is
resolved against the starting directory. Any other value, or `rust` without an
executable MSW_RUST_BIN, exits 2 before any check runs. MSW_RUST_BIN is
required without MSW_IMPL too, because floor.py reads frontmatter through
its `tool frontmatter show`. size.py stays on
Python either way. Under Rust the `--components` reasons are expected after
`plan-floor: ` instead of `floor.py: `, and the checks of Python internals or
wording are skipped, each printing the Rust test that covers it and failing
unless that `#[test]` fn exists in the file it names: the two missing-`yq`
checks, the git-logging object store check, the catch-all's `internal
error` line (its exit 2 and one line still checked), the forged fetch's
exact line (its exit 2 and `fetch` still checked), and the glob
semantics, authority triggers and span checks, which load the scripts.

Checks:

- config: the checkout's config has no pipeline.approve_plan and has the
  expected pipeline.plan.approval and pipeline.non_production;
- verdict shape, on every case that exits 0 or 1: the verdict's keys in
  order, version 4, the 16 rule identifiers in order across `rules` and
  `not_evaluated`, which is empty or the footprint rules after a `footprint`
  hit, results and reasons, `verdict` against the rules and the exit code,
  `plan`, `issue_document`, `analysis` and `screen` against the files given
  (null when not given),
  `components` against --components, `base.commit`, `mode` and the printed
  lines;
- clean base: a footprint modelled on #20 is clean on every rule, also
  with a `## TL;DR` section after the summary line, and is accepted with
  `mode: dangerously-auto`, which the verdict records, with one stderr
  warning naming `pipeline.plan.approval.mode`; with
  `pipeline.landing.mode: dangerously-auto` the one warning names that
  key; under `mode: human` the floor does not run: exit 2, no verdict and
  the reason;
- single-rule hits: each rule hit by a case derived from the clean base,
  and each limit clean at its value and a hit one over; tests/** and
  xtask/** in the tooling component are clean on both require-human
  rules, and .github/workflows/**, also differently cased, is a
  `require-human-paths` hit; crates/rules/** and crates/github/** have a
  component, both in domain; with two components a path in either is clean
  on `component-scope` and a path outside both is a hit naming both, and
  `agents` among two components is one `require-human-components` reason;
- footprint unusable: missing, misplaced, malformed and badly shaped
  footprints, and each bad path form, are `footprint` hits with the
  footprint rules not evaluated and the document rules evaluated; each
  footprint that is not strict JSON (invalid, a trailing comma, reported at
  the comma, a duplicate key, NaN, extra data, a control character, a
  double comma, nesting deeper than 512, a syntax error before such
  nesting, which is the one reported, one after it, where the nesting is
  reported, a number right before the deep container, a syntax error at
  it, a `\\u` escape with a non-hex digit, at its `u`, an integer
  outside u64 and one of 5000 digits) has its exact reason;
- base ref: with a worktree config and a HEAD commit that drop a
  require_human path, `--base` at the earlier commit still gives the hit;
- historic fixtures: fixtures/plan-{9,12,14,19,20,10}.md, with a
  Verification table and Questions appended, against the real config give
  the expected 16 results and reasons, plan-10.md a `require-human-paths`
  hit naming AGENTS.md; at `nodocs`, plan-20.md and plan-10.md are also
  `first-of-kind` hits;
- blocking-questions: every case gets a result record without questions
  unless it gives its own; with a record beside the analysis or the plan,
  each `must_decide` or `recommended` object is one hit naming it, cut to
  200 characters, and an `assumption` none, whatever the prose's
  `## Questions` bullets say; without a record, the frontmatter header's
  questions are read the same way, in the analysis and the plan; a document
  with neither is a hit, and so is an unclosed, list, empty or
  unknown-kind frontmatter; a record that is not strict JSON (truncated, a
  duplicate key, NaN), not an object, without a `questions` list, with a
  string question, an unknown kind or a question that is not a string is a
  hit naming its fixed cause; no --analysis is a hit;
- acceptance-criteria: a dropped, added, reworded or repeated criterion, a
  criterion's indented later paragraph left out, no criteria, no criteria
  section, two Verification sections, a table without its `---` row and no
  --issue-document are hits naming the criterion or the cause; whitespace
  differences, wrapped criteria, a later paragraph quoted, `\\|`, other
  list markers and task boxes, reordered rows, the decoy in comments and
  CRLF are clean;
- first-of-kind: `cli` at `real`, `runner` (revert only) and `domain`
  (other case only) are hits, and so are `core,cli` (one reason, for
  `cli`), `cli,runner` (one reason each), an issue kind other than
  implementation, a header whose components are another set, a repeated
  or missing header line, the old `- **Component:**` line and no
  --issue-document; `cli` at `dropped`, `api` (`feat(api)!:`), `docs`,
  `core` and `core,web` (both scoped by `feat(core,web):`) and `docs,web`
  with the header in another order are clean;
- production lines: an eight-key footprint is measured by production_lines,
  clean at the lines limit and a hit one over, whatever estimated_lines,
  with a fixture among its files or without a non-production file; the hit
  names production_lines when they are below estimated_lines or a file is
  non-production, and lines when they equal estimated_lines without one;
  production_lines above estimated_lines, negative or `true` is a
  `footprint` hit;
- dependency screen, with records shaped as dependencies/screen.py writes
  them: no packages with no record or with an empty one, and a package
  screened without a disqualifier but with alarming evidence (a large size,
  900 transitive dependencies, a changed publisher, one day old) are clean;
  five packages, all screened, exit 0 with no `limit-new-dependencies` rule
  anywhere in the verdict; each of the four disqualifiers, two together, an
  `unscreened` package with its reason, packages with no --screen, a
  declared package the record does not list, a record package the
  footprint does not declare or declares in another manifest, a package
  listed twice, and a record that is not strict JSON, not an object, of
  another tool, `version` true or 2, `mode` review, `packages` not a list,
  or a package without a name, with another status, an unknown or a
  repeated disqualifier, are `dependency-screen` hits with their exact
  reasons; an unusable record is a hit without packages declared too;
  record text in a reason is one line, cut to 200 characters; and after a
  `footprint` hit, `dependency-screen` is not evaluated;
- per-component limits, at `component-limits` (docs lines 400, web lines
  500 and files 12, cli lines 400): a docs plan of 350 lines is clean, of
  401 a hit naming the override, a tooling plan one line over the flat
  lines limit a hit, and the docs plan's files limit stays 10; with several
  components each key takes the largest override: `docs,web` and `web,docs`
  are clean at 500 lines and a hit at 501 naming web's override, `docs,web`
  is clean at 12 files, `docs,tooling` keeps the flat files limit, and the
  tie of `docs,cli` and `cli,docs` at 400 lines names the first component's
  override;
- unusable input: bad arguments (among them an empty, a repeated and an
  undefined name in --components, each with its reason), plans, documents (missing, unreadable, not
  UTF-8, given twice or with an empty value), refs and configs (among them
  a `min_confidence` of 89, 101, `true` or `"95"`, a
  limits_by_component or non_production of the wrong shape, the removed
  `new_dependencies` limit in `limits` or in limits_by_component, and a
  config in the shape before the stage blocks, which names the missing
  pipeline.plan.approval under Python), screen
  records (missing, unreadable, not UTF-8, given twice or with an empty
  value), result records beside the analysis or the plan (a directory, not
  UTF-8), gate commands with an open quote or a trailing backslash, a
  config that is not YAML, one that is not UTF-8, one with a duplicate key
  and a missing `yq`, exit 2 and leave no verdict file, even a stale one;
  each missing, unreadable or not UTF-8 plan, document or result record,
  the base without a config, each split gate command and the configs that
  are not YAML, not UTF-8 or hold a duplicate key with its exact reason,
  the same under Rust; the configs that do not load are commits kept aside under
  refs/selftest/, so HEAD stays at `dropped`;
- verdict errors: a verdict path that is a directory, and a read-only
  outputs directory with or without a stale verdict, exit 2 with a one-line
  error and no traceback; with a stale verdict the line names it, and
  without one it is the catch-all's `floor.py: internal error: unexpected
  PermissionError`;
- glob semantics: floor.py's glob_to_regex matches a pinned table of
  patterns by paths, and pinned edge cases;
- decision record shape, on every decision run that exits 0 or 1: the
  record's keys (version 3) and each layer's keys in order, the subject, the
  mode, `min_confidence` (90 unless the config sets it), the floor layer's
  rules equal to the verdict's, the confidence, band, hard triggers, doubts
  and reason consistent with each other and equal to the envelope's,
  harness and model equal to the arguments, `as_configured` against the
  config, `judged_decision` and `decision` recomputed from the layers, the
  threshold, `as_configured` and the mode, the judgement's reasons (its
  confidence and band, then the unusable triggers as `hard trigger`, the
  authority triggers as `requires the maintainer`, or, with no trigger, a
  confidence below `min_confidence`), the exit code, and stdout: the
  auto-approval comment for `auto`, the shadow-record comment in `shadow`
  mode, empty otherwise;
- bands under `judged` with the default threshold of 90: `blocked` 0 with
  each unusable hard trigger, `uncertain` 1 and 49, `needs-review` 50
  and 79 and `likely-safe` 80 and 89 are `human`; `likely-safe` 90 and 94
  and `safe` 95 and 100 are `auto`; a floor hit with `safe` 100 is `human`;
  each authority trigger, and all four together, at `safe` 100 with a clean
  floor are `human` with a usable judgement and the reason `requires the
  maintainer`, and `weakens-safeguard` at `needs-review` 62 is `human`;
  each unusable trigger at `safe` 100 and `needs-review` 60, and `blocked`
  with only `credentials`, are unusable, and `blocked` with
  `criterion-not-met` and `credentials` is usable; under `shadow`, `blocked`
  with an unusable and an authority trigger shows the unusable one in the
  shadow record's Hard triggers row and the authority one in its
  Confidence row;
  AUTHORITY_TRIGGERS here are decision.py's and a subset of HARD_TRIGGERS;
- thresholds: at `min_confidence` 95, 94 is `human` and 95 `auto`; at 100,
  99 is `human` and 100 `auto`;
- malformed envelopes, each `human` with the judgement unusable: a missing
  or non-UTF-8 assessment, no envelope, two envelopes, an unclosed or a
  four-backtick fence, not JSON, a lone surrogate escape in the reason or a
  doubt, a list, a duplicate key, NaN, a missing,
  extra or reordered key, a confidence that is a boolean, float or string or
  is -1 or 101, an unknown band, a range (`80-94`) or a display name
  (`Likely safe`) as the band, a confidence outside its band's range,
  `blocked` without a trigger, an unusable trigger outside `blocked`, an
  unknown or repeated trigger, triggers that are not a list, an empty,
  format-only or non-string reason, a doubt missing a field or with an
  empty one, 11
  doubts, `safe` with a doubt, `likely-safe` without one, a `Risk:` line, a
  summary confidence that differs from the envelope's, a summary in the old
  risk form, without a reason or missing, and no title; trailing spaces on
  the fence lines, CRLF and a leading frontmatter still give `auto`;
- decision under `judged`: a floor hit, a missing or unparsable verdict, a
  verdict edited to break each
  binding (the documents' sha256 too), a verdict made without the documents
  or with another issue document or analysis, a forged verdict that is
  consistent in itself but differs from what floor.py gives for the plan
  and documents (a `first-of-kind` hit set clean), and with a floor made
  for `docs,web` the decision given `web,docs` or `docs` (the components
  problem named) are `human`, with the floor layer unusable, while
  `docs,web` gives `auto`; a harness or model other than the config's
  sets `as_configured` false and gives `human`; a `blocking-questions` hit
  and a `footprint` hit give a usable floor layer equal to the verdict; with
  result records beside the analysis and the plan, a `must_decide` object
  gives a usable floor layer holding its hit and records of assumptions
  only give `auto`, while a record rewritten after the floor ran makes the
  floor layer unusable;
- decision under `human`: exit 2 and no record, with or without the
  assessment arguments, and the reason; under `shadow`: `human` with
  `judged_decision` recorded, and exit 2 without the assessment arguments;
  under `dangerously-auto`, run without the assessment arguments: a clean
  floor gives `auto`, record version 4 with a `not-run` judgement and the
  auto-approval comment stating the mode with no assessment, a floor hit
  or a missing verdict gives `human`, stderr holds the warning naming the
  key before the `decision:` line, which says `judgement not run`, and the
  assessment arguments, all four or only some, exit 2 with no record;
  these floor-only runs do not go through `Decider.run`, so
  `plan_decision.jsonl` records none of them;
- old mode names: `always` and `never` are unusable input to the floor,
  each naming its replacement;
- the comments: the auto-approval comment's heading, floor line,
  Confidence row (the band's display name and score, the authority triggers
  listed, the threshold and the reason), Hard triggers row, one Doubt row
  per doubt and veto paragraph; the shadow-record comment's heading and
  rows, also for an unusable
  judgement; and in both, model and session text, a hostile reason and
  doubt among it, only inside code spans of at most 600 characters, a long
  doubt's and reason's marked `… (truncated)`;
- decision and the glossary: under `judged`, with a glossary at the base,
  a plan whose `## Glossary` block adds, changes and removes terms gives
  `auto` and an auto-approval comment listing them between the Assessment
  row and the veto paragraph: an Adds row with the term, kind and
  definition, a Changes row with the new and old definitions, the old kind
  and the aliases, `see` and `replaces` gained and lost, and Removes rows
  with the old definition or none, its hostile text only in code spans; a
  section of `None.`, no section, an unusable section and an unusable
  glossary at the base each give their one line; with no glossary at the
  base every term is an add; the shadow record lists no glossary changes;
- decision unusable input: bad arguments (an empty, a repeated and an
  undefined name in --components among them), plans, refs and configs, a
  missing, unreadable or non-UTF-8 issue document, analysis or screen
  record, a screen record given twice or with an empty value, a missing
  `yq` and a record path that is a directory exit 2, print nothing
  to stdout and leave no record, even a stale one;
- decision and the screen: in `shadow` mode a two-package record gives a
  `dependency-screen` hit and, right after the Floor row, one Package row
  per declared package with its version, status, disqualifiers (advisory
  ids, the name a typosquat imitates) and evidence, and the footprint in
  brief counts declared packages; a hostile package name and version stay
  inside code spans; under `judged` a screened package with the matching
  --screen gives a usable, clean floor layer, `auto` and its Package row in
  the auto-approval comment; a verdict made without --screen but decided
  with it, made with it but decided without, or decided with another
  record give `human`, the floor layer unusable and only the screen binding
  named;
- object store, with every run's TMPDIR an empty sandbox directory: a git
  on PATH that logs its arguments shows the store made there and the base,
  the config and the history read through `--git-dir` at it; a replace ref
  on the base (a looser config), info/grafts, GIT_GRAFT_FILE,
  `git replace --graft`, GIT_REPLACE_REF_BASE and a commit-graph patched in
  its CDAT chunk to give the base no parents (cutting off its only `(cli)`
  commit) each fool a plain git command and leave floor.py's verdict the
  untampered one, and so do GIT_DIR and GIT_OBJECT_DIRECTORY at a decoy
  repository; a loose config blob of the base overwritten with another
  blob, which a plain `git show` then shows, makes floor.py and decision.py
  exit 2 with one line naming the fetch and no verdict or record, even a
  stale one; a .git/shallow forged in the job repository below the base's
  `(cli)` commit makes floor.py exit 2 with one line naming the fetch and no
  verdict; a copy of the repository at a path holding `%41`, next to a
  decoy repository at the path git would decode that to, gives the
  untampered verdict; a repository with extensions.partialClone exits 2; and no
  `msw-floor-objects-*` store is left after clean and exit 2 runs; under
  Python, the forged fetch's line is the command and its exit status
  (`exit code N` or `no exit code`, as the runner words it), with no git
  error output after it;
- sizes, of size.py: the lines floor at every boundary of design §5's
  bands; in `plan` mode, a plan judged S with production_lines 300 prints
  `size: L` and the raised-size line, one judged XL or L only its size, a
  seven-key footprint's estimated_lines raises the same, and a missing or
  malformed `## Size` (no section, two, one only inside a fence, the wrong
  position, `size: l`, `Size: L`, `size: XXL`, trailing text, a leading
  space, no or four reasons, an empty bullet, prose, a continuation line,
  a nested bullet, a fence) prints the lines floor and the no-usable-size
  line; blank lines between reasons, CRLF, one or three reasons, trailing
  spaces and tabs on the heading, size line and reasons, and a section
  ended right by the next heading are usable; in `analysis` mode the size
  is the frontmatter's, every size name prints, a `## Size` in the prose is
  ignored, and a frontmatter without `size`, with a lower-case or unknown
  value, no, four or a blank reason, a CRLF document, a prose-only
  `## Size` with no frontmatter, a plan given as an analysis and a failed
  analysis without `size` exit 1 with one line; bad arguments, an unknown
  mode, a missing or non-UTF-8 file in either mode, an unusable footprint
  and a json fence in a plan's Size exit 2 with nothing on stdout; and the clean base with a
  `## Size` section after the footprint is clean on every floor rule;
- standard library: every import of floor.py, decision.py, size.py and
  selftest.py is in the standard library.
- source: floor.py's source has no `{exc}`, `{exc!`, `exc.msg`,
  `str(exc)` or `.stderr.decode`, so no exception's text or program's
  error output reaches what it prints.

Prints one `ok` or `FAIL` line per check and exits 0 only when all passed.
"""

import ast
import copy
import hashlib
import importlib.util
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import unicodedata
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
FLOOR = HERE / "floor.py"
DECISION = HERE / "decision.py"
SIZE = HERE / "size.py"
FIXTURES = HERE / "fixtures"
ROOT = HERE.parents[2]
CONFIG = ROOT / ".mintswarm" / "config.yaml"
CONFIG_PATH = ".mintswarm/config.yaml"
SETUP_PATH = ".mintswarm/dogfood/project-setup.yaml"
SETUP = """project: selftest
repositories:
  - { repo_key: selftest--repo, repo: selftest/repo, work_branch: master }
trackers:
  - { tracker_key: selftest--repo, repo: selftest/repo }
locations:
  definitions: { repo: selftest/repo, ref: master, path: .mintswarm }
  settings: { repo: selftest/repo, ref: master, path: .mintswarm }
memories: { backend: github-branch, repo: selftest/repo, branch: mintswarm-memories }
decision_tracker: selftest--repo
"""
GLOSSARY_PATH = ".mintswarm/glossary.yaml"
VERDICT = Path(".mintswarm/job/outputs/floor.json")
RECORD = Path(".mintswarm/job/outputs/decision.json")


def usage_error(message):
    print(f"selftest.py: {message}", file=sys.stderr)
    sys.exit(2)


def resolve_command():
    """The mintswarm-runner binary under MSW_IMPL=rust, or None for the Python scripts.

    MSW_RUST_BIN is required under both: floor.py reads frontmatter through its `tool frontmatter show`.
    It is made absolute in the environment the scripts inherit."""
    impl = os.environ.get("MSW_IMPL", "")
    if impl not in ("", "rust"):
        usage_error(f"MSW_IMPL must be unset, empty or rust, not {impl!r}")
    binary = os.environ.get("MSW_RUST_BIN", "")
    if binary == "":
        usage_error("MSW_RUST_BIN must name the mintswarm-runner binary")
    path = Path(binary).resolve()
    if not path.is_file() or not os.access(path, os.X_OK):
        usage_error(f"MSW_RUST_BIN is not an executable file: {path}")
    os.environ["MSW_RUST_BIN"] = str(path)
    return str(path) if impl == "rust" else None


RUST = os.environ.get("MSW_IMPL", "") == "rust"
RUST_BIN = resolve_command()
RUST_TOOLS = {FLOOR: "plan-floor", DECISION: "plan-decision"}
FLOOR_PREFIX = "plan-floor: " if RUST else "floor.py: "
DECISION_PREFIX = "plan-decision: " if RUST else "decision.py: "
# floor.py's line for a failed fetch into the object store: no git error output after it.
FETCH_FAILED = re.compile(
    r"floor\.py: the fetch from the job repository into a fresh object store failed "
    r"\([^)]*, (?:exit code \d+|no exit code)\)"
)
# Exception text floor.py must never print: what an exception would put into a message.
EXCEPTION_TEXT = (r"\{exc\}", r"\{exc!", r"exc\.msg", r"str\(exc\)", r"\.stderr\.decode")


def tool_argv(script: Path, args: list) -> list:
    """The argv that runs floor.py or decision.py, or under Rust its `tool` command."""
    if RUST:
        return [RUST_BIN, "tool", RUST_TOOLS[script], *args]
    return [sys.executable, str(script), *args]


RULES = [
    "footprint",
    "require-human-paths",
    "require-human-components",
    "component-scope",
    "no-component",
    "limit-files",
    "limit-lines",
    "limit-new-files",
    "dependency-screen",
    "external-steps",
    "gate-changes",
    "tests-none",
    "overridden-assumptions",
    "blocking-questions",
    "acceptance-criteria",
    "first-of-kind",
]
FOOTPRINT_RULES = RULES[1:13]
DOCUMENT_RULES = RULES[13:]
VERDICT_KEYS = [
    "tool",
    "version",
    "plan",
    "issue_document",
    "analysis",
    "screen",
    "components",
    "base",
    "config",
    "mode",
    "verdict",
    "rules",
    "not_evaluated",
]
SEEDS = [
    "docs(docs): seed",
    "feat(agents): seed",
    "chore(tooling): seed",
    "feat(web): seed",
    "feat(api)!: seed",
    "feat(core,web): seed",
    'Revert "feat(runner): seed"',
    "feat(Domain): seed",
]
CRITERIA = [
    "The floor reads the issue document and the analysis.",
    "A reason names the criterion it is about.",
    "A cell may quote `a | b` with its bar escaped.",
]
EXPECTED_APPROVAL = {
    "mode": "shadow",
    "require_human": {
        "components": ["agents"],
        "paths": [
            ".mintswarm/config.yaml",
            ".mintswarm/dogfood/github/**",
            "AGENTS.md",
            "CLAUDE.md",
            ".github/workflows/**",
        ],
    },
    "limits": {"files": 10, "lines": 500, "new_files": 3},
    "limits_by_component": {
        "domain": {"lines": 2000, "files": 15, "new_files": 12},
        "runner": {"lines": 2000, "files": 15, "new_files": 12},
    },
}
EXPECTED_NON_PRODUCTION = [
    "**/tests/**",
    "**/*selftest*",
    "**/test_*.py",
    "**/*_test.*",
    "**/*.test.*",
    "**/*.spec.*",
    "**/fixtures/**",
    "**/Cargo.lock",
    "**/pnpm-lock.yaml",
    ".claude/agents/msw-*.md",
]
HUMAN_REFUSED = "mode human: the floor does not run"


def mode_warning(key: str) -> str:
    """The warning a config with key set to dangerously-auto gives, after the tool's prefix and `warning: `."""
    skipped = "landing stage" if key == "pipeline.landing.mode" else "assessment"
    return f"{key} is dangerously-auto: no {skipped} runs, and a clean floor approves without a person"


CLEAN_BASE = {
    "files": ["CONTRIBUTING.md", "docs/architecture/repository-layout.md"],
    "new_files": [],
    "estimated_lines": 6,
    "new_dependencies": [],
    "external_steps": [],
    "gate_changes": [],
    "overridden_assumptions": [],
}
TLDR = (
    "## TL;DR\n\n"
    "- Changes: `CONTRIBUTING.md` and `docs/architecture/repository-layout.md`.\n"
    "- Approach: one step with files: as declared, documenting the layout.\n"
    "- Left out: no code, no gate and no change to `.mintswarm/config.yaml`.\n"
    "- Maintainer: approval only.\n\n"
)
HISTORIC = {
    "plan-9.md": (
        "agents",
        {
            "require-human-components",
            "limit-files",
            "gate-changes",
        },
    ),
    "plan-12.md": (
        "agents",
        {
            "require-human-paths",
            "require-human-components",
            "limit-lines",
            "gate-changes",
        },
    ),
    "plan-14.md": (
        "agents",
        {
            "require-human-paths",
            "require-human-components",
            "limit-files",
            "limit-lines",
            "limit-new-files",
            "external-steps",
            "gate-changes",
        },
    ),
    "plan-19.md": ("tooling", {"external-steps"}),
    "plan-20.md": ("docs", set()),
    "plan-10.md": ("docs", {"require-human-paths"}),
}
DEFAULT = object()  # Runner.run: generate the document
NO_ASSESSMENT = object()  # Decider.decide: no assessment arguments


class SelfTest:
    def __init__(self):
        self.failed = 0
        self.passed = 0

    def check(self, name: str, condition: bool, detail: str = "") -> bool:
        if condition:
            self.passed += 1
            print(f"ok   {name}")
        else:
            self.failed += 1
            print(f"FAIL {name}" + (f": {detail}" if detail else ""))
        return condition


T = SelfTest()


def skip_under_rust(check: str, test, path: str) -> None:
    """Under Rust, skip a check of Python internals or wording; the Rust test `test` in `path` covers it.

    `test` is one test name or a tuple of them. The self-test fails unless each is a `#[test]` fn in `path`.
    """
    tests = (test,) if isinstance(test, str) else tuple(test)
    try:
        text = (ROOT / path).read_text(encoding="utf-8")
    except OSError:
        text = ""
    missing = [t for t in tests if not re.search(r"#\[test\]\s+fn " + re.escape(t) + r"\(", text)]
    if missing:
        T.check(f"skip {check}", False, f"no #[test] fn {', '.join(missing)} in {path}")
    else:
        print(
            f"skip {check}: under Rust, {' and '.join(tests)} in {path} {'covers' if len(tests) == 1 else 'cover'} it"
        )


# --- sandbox --------------------------------------------------------------


class Sandbox:
    def __init__(self, tmp: Path):
        self.tmp = tmp
        self.repo = tmp / "repo"
        self.cases = self.repo / "cases"
        home = tmp / "home"
        home.mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(
            {
                "HOME": str(home),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_AUTHOR_NAME": "floor selftest",
                "GIT_AUTHOR_EMAIL": "selftest@example.invalid",
                "GIT_COMMITTER_NAME": "floor selftest",
                "GIT_COMMITTER_EMAIL": "selftest@example.invalid",
                "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
                "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
            }
        )
        self.store_tmp = tmp / "tmpdir"  # TMPDIR of every run: the floors' object stores go here
        self.store_tmp.mkdir()
        env["TMPDIR"] = str(self.store_tmp)
        self.env = env
        self.repo.mkdir()
        self.cases.mkdir()
        self.git("init", "-q", "-b", "master")
        # The project setup file the Rust floor tools read the project record from, untracked, so no committed tree
        # changes: one repository on master, with both locations at .mintswarm.
        setup = self.repo / SETUP_PATH
        setup.parent.mkdir(parents=True)
        setup.write_text(SETUP, encoding="utf-8")
        self.counter = 0
        self.series = ""

    def git(self, *args: str) -> str:
        proc = subprocess.run(["git", *args], cwd=self.repo, env=self.env, capture_output=True, text=True)
        if proc.returncode != 0:
            raise RuntimeError(f"git {' '.join(args)} failed: {proc.stderr.strip()}")
        return proc.stdout.strip()

    def commit_config(self, data: bytes, message: str) -> str:
        path = self.repo / CONFIG_PATH
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        self.git("add", CONFIG_PATH)
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def commit_config_aside(self, data: bytes, name: str) -> str:
        """A config commit on top of HEAD, kept under refs/selftest/<name>, with HEAD and the worktree put back."""
        head = self.git("rev-parse", "HEAD")
        commit = self.commit_config(data, name)
        self.git("update-ref", f"refs/selftest/{name}", commit)
        self.git("reset", "-q", "--hard", head)
        return commit

    def commit_files_aside(self, files: dict, name: str) -> str:
        """A commit of files ({path: bytes}) on top of HEAD, kept under refs/selftest/<name>, with HEAD and the
        worktree put back."""
        head = self.git("rev-parse", "HEAD")
        for path, data in files.items():
            (self.repo / path).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / path).write_bytes(data)
            self.git("add", path)
        self.git("commit", "-q", "--allow-empty", "-m", name)
        commit = self.git("rev-parse", "HEAD")
        self.git("update-ref", f"refs/selftest/{name}", commit)
        self.git("reset", "-q", "--hard", head)
        return commit

    def in_series(self, series: str, check, *args) -> None:
        """Run check(*args) with the cases it writes numbered in a series of their own, `cases/<series>NNN-…`, so
        the cases written after it keep the numbers the captured parity fixtures hold."""
        kept = self.counter, self.series
        self.counter, self.series = 0, series
        try:
            check(*args)
        finally:
            self.counter, self.series = kept

    def commit_empty(self, message: str) -> str:
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def write_plan(self, name: str, content) -> str:
        self.counter += 1
        rel = f"cases/{self.series}{self.counter:03d}-{name.replace(' ', '-').replace('/', '_')[:40]}.md"
        data = content.encode("utf-8") if isinstance(content, str) else content
        (self.repo / rel).write_bytes(data)
        return rel

    def exec(self, args: list, env: dict = None, script: Path = FLOOR):
        return subprocess.run(
            tool_argv(script, args),
            cwd=self.repo,
            env=env or self.env,
            capture_output=True,
            text=True,
        )

    def floor(self, args: list, env: dict = None):
        stale = self.repo / VERDICT
        stale.parent.mkdir(parents=True, exist_ok=True)
        stale.write_text('{"stale": true}\n', encoding="utf-8")
        proc = self.exec(args, env)
        verdict = None
        if stale.exists():
            try:
                verdict = json.loads(stale.read_text(encoding="utf-8"))
            except ValueError:
                verdict = "unparsable"
        return proc, verdict


def yq_json(path: Path) -> dict:
    proc = subprocess.run(["yq", "-o=json", ".", str(path)], capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(f"yq failed on {path}: {proc.stderr.strip()}")
    return json.loads(proc.stdout)


def as_json(config: dict) -> bytes:
    return (json.dumps(config, indent=2) + "\n").encode("utf-8")


# --- plans ----------------------------------------------------------------


def footprint_block(footprint: dict) -> str:
    return json.dumps({"footprint": footprint}, indent=2)


def plan_tail(rows: list = None, questions: str = "", extra: str = "") -> str:
    """The plan's Verification table, one row per criterion (bars escaped), and its Questions."""
    rows = [c.replace("|", "\\|") for c in CRITERIA] if rows is None else rows
    table = "".join(f"| {row} | checked by selftest.py |\n" for row in rows)
    return (
        f"\n## Verification\n\n| Acceptance criterion | Test or check |\n| --- | --- |\n{table}{extra}\n"
        f"## Questions\n\n{questions}"
    )


def plan_text(
    block: str = None,
    footprint: dict = None,
    approach: str = "",
    between: str = "",
    section: str = "## Footprint\n\n",
    opener: str = "```json",
    closer: str = "```\n",
    after: str = "",
    tail: str = None,
    tldr: str = "",
) -> str:
    if block is None:
        block = footprint_block(footprint if footprint is not None else CLEAN_BASE)
    return (
        "# Plan: selftest case\n\nGenerated by selftest.py.\n\n"
        f"{tldr}## Approach\n\nA generated case.\n{approach}\n"
        "## Steps\n\n1. **Change** — files: as declared.\n\n"
        f"{between}{section}{opener}\n{block}\n{closer}{after}"
        f"{plan_tail() if tail is None else tail}"
    )


def criteria_list(criteria: list = None) -> str:
    return "".join(f"{i}. {c}\n" for i, c in enumerate(CRITERIA if criteria is None else criteria, 1))


def issue_document(
    components: str = "docs", kind: str = "implementation", criteria: str = None, header: str = None
) -> str:
    """An issue document as the session writes it, with a decoy criteria section in its comments; components is
    the --components value, written comma-separated with a space as the header lists them."""
    if header is None:
        names = ", ".join(components.split(","))
        header = f"- **Issue:** #99\n- **Kind:** {kind}\n- **Components:** {names}\n- **Labels:** mintswarm\n"
    return (
        f"# Selftest issue\n\n{header}\n"
        "## Problem\n\nA generated issue.\n\n"
        f"## Acceptance criteria\n\n{criteria_list() if criteria is None else criteria}\n"
        "## Comments\n\n### someone, 2026-01-01\n\nA comment with its own heading.\n\n"
        "## Acceptance criteria\n\n1. A decoy criterion that only a comment states.\n"
    )


def analysis_document(questions: str = "", heading: str = "## Questions") -> str:
    return (
        "# Analysis: selftest case\n\nGenerated by selftest.py.\n\n"
        "## What is asked\n\nA generated case.\n\n"
        f"{heading}\n\n{questions}"
    )


def result_record(questions: list) -> str:
    """A result record as save-output.py writes it, with one question object per (kind, question) pair."""
    objects = [
        {
            "id": f"q{i}",
            "kind": kind,
            "question": question,
            "why": "A generated case.",
            "shape": "yes_no",
            "options": [],
            "recommendation": None,
            "references": [],
        }
        for i, (kind, question) in enumerate(questions, 1)
    ]
    status = "complete" if all(kind == "assumption" for kind, _ in questions) else "needs_input"
    record = {
        "status": status,
        "artefact": "analysis",
        "round": 1,
        # the record is written without its document, so the digest is a fixed value
        "outputs": [
            {
                "kind": "analysis",
                "path": ".mintswarm/job/outputs/analysis.md",
                "sha256": "5f" * 32,
            }
        ],
        "questions": objects,
        "reason": "",
        "commit": None,
        "pr_title": None,
    }
    return json.dumps(record, indent=2) + "\n"


def write_record(document: Path, content) -> Path:
    """Write the result record beside document, named as save-output.py names it; content is text or bytes."""
    path = document.with_name(document.name[: -len(".md")] + ".result.json")
    path.write_bytes(content.encode("utf-8") if isinstance(content, str) else content)
    return path


def historic(fixture: str) -> bytes:
    """A historic fixture with the Verification table and Questions the plan stage now adds."""
    return (FIXTURES / fixture).read_bytes() + plan_tail().encode("utf-8")


def base(**changes) -> dict:
    footprint = copy.deepcopy(CLEAN_BASE)
    footprint.update(changes)
    return footprint


def replaced(text: str, old: str, new: str) -> str:
    if old not in text:
        raise RuntimeError(f"selftest bug: {old!r} not in the generated block")
    return text.replace(old, new, 1)


# --- verdict checks -------------------------------------------------------


def check_shape(name: str, proc, verdict, args: dict, commit: str, mode: str) -> bool:
    problems = []
    if not isinstance(verdict, dict):
        return T.check(
            f"{name}: verdict shape", False, f"no verdict file (exit {proc.returncode}): {proc.stderr.strip()}"
        )
    if list(verdict) != VERDICT_KEYS:
        problems.append(f"keys {list(verdict)}")
    rules = verdict.get("rules", [])
    skipped = verdict.get("not_evaluated", [])
    names = [r.get("rule") for r in rules]
    if skipped not in ([], FOOTPRINT_RULES) or names != [n for n in RULES if n not in skipped]:
        problems.append(f"rule identifiers not the {len(RULES)} in order, with none or the footprint rules skipped")
    elif skipped and rules[0].get("result") != "hit":
        problems.append("footprint rules skipped without a footprint hit")
    for r in rules:
        if list(r) != ["rule", "result", "reasons"]:
            problems.append(f"rule keys {list(r)}")
        elif r["result"] not in ("hit", "clean"):
            problems.append(f"{r['rule']}: result {r['result']!r}")
        elif not isinstance(r["reasons"], list) or not all(isinstance(x, str) for x in r["reasons"]):
            problems.append(f"{r['rule']}: reasons not strings")
        elif (r["result"] == "hit") != bool(r["reasons"]):
            problems.append(f"{r['rule']}: {r['result']} with {len(r['reasons'])} reasons")
    hit = any(r.get("result") == "hit" for r in rules)
    if verdict.get("verdict") != ("hit" if hit else "clean"):
        problems.append(f"verdict {verdict.get('verdict')!r} against the rules")
    if proc.returncode != (1 if hit else 0):
        problems.append(f"exit {proc.returncode} with verdict {verdict.get('verdict')!r}")
    if verdict.get("tool") != "mintswarm-plan-floor" or verdict.get("version") != 4:
        problems.append("tool or version")
    for key in ("plan", "issue_document", "analysis", "screen"):
        path = args.get(key)
        bound = (
            None
            if path is None
            else {"path": path, "sha256": hashlib.sha256((args["cwd"] / path).read_bytes()).hexdigest()}
        )
        if verdict.get(key) != bound:
            problems.append(f"{key} {verdict.get(key)}, expected {bound}")
    if verdict.get("components") != args["components"].split(","):
        problems.append("components")
    if verdict.get("base") != {"ref": args["base"], "commit": commit}:
        problems.append(f"base {verdict.get('base')}, expected commit {commit}")
    if verdict.get("config") != CONFIG_PATH:
        problems.append("config")
    if verdict.get("mode") != mode:
        problems.append(f"mode {verdict.get('mode')!r}, expected {mode!r}")
    lines = proc.stdout.splitlines()
    expected = []
    for r in rules:
        line = f"{r.get('result')!s:7} {r.get('rule')}"
        if r.get("reasons"):
            line += f": {r['reasons'][0]}"
        expected.append(line)
    expected.append(f"floor: {verdict.get('verdict')}")
    if lines != expected:
        problems.append(f"stdout {lines!r}")
    return T.check(f"{name}: verdict shape", not problems, "; ".join(problems))


class Runner:
    def __init__(self, sb: Sandbox, commits: dict):
        self.sb = sb
        self.commits = commits

    def run(
        self,
        name: str,
        content,
        components: str = "docs",
        config: str = "real",
        ref: str = None,
        commit: str = None,
        mode: str = None,
        issue=DEFAULT,
        analysis=DEFAULT,
        screen=None,
        analysis_record=DEFAULT,
        plan_record=DEFAULT,
    ):
        """issue and analysis: DEFAULT (generated, clean), None (not given), or the content to give; screen:
        None (not given) or the content of the screen record to give; analysis_record and plan_record: DEFAULT
        (a record without questions), None (no record) or the content of the result record written beside the
        analysis or the plan."""
        mode = mode or EXPECTED_APPROVAL["mode"]
        plan = self.sb.write_plan(name, content)
        ref = ref or self.commits[config]
        commit = commit or self.commits[config]
        args = ["--plan", plan, "--components", components, "--base", ref]
        documents = {}
        for key, flag, value, generated in (
            ("issue_document", "--issue-document", issue, lambda: issue_document(components=components)),
            ("analysis", "--analysis", analysis, analysis_document),
        ):
            if value is None:
                documents[key] = None
                continue
            documents[key] = self.sb.write_plan(f"{name} {key}", generated() if value is DEFAULT else value)
            args += [flag, documents[key]]
        for path, record in ((documents["analysis"], analysis_record), (plan, plan_record)):
            record = result_record([]) if record is DEFAULT else record
            if path is not None and record is not None:
                write_record(self.sb.repo / path, record)
        documents["screen"] = None
        if screen is not None:
            documents["screen"] = self.sb.write_plan(f"{name} screen", screen)
            args += ["--screen", documents["screen"]]
        proc, verdict = self.sb.floor(args)
        check_shape(
            name,
            proc,
            verdict,
            {"cwd": self.sb.repo, "plan": plan, "components": components, "base": ref, **documents},
            commit,
            mode,
        )
        return proc, verdict


def results_of(verdict) -> dict:
    if not isinstance(verdict, dict):
        return {}
    return {r["rule"]: r["result"] for r in verdict.get("rules", [])}


def reasons_of(verdict, rule: str) -> list:
    if not isinstance(verdict, dict):
        return []
    for r in verdict.get("rules", []):
        if r["rule"] == rule:
            return r["reasons"]
    return []


def expect_hit(
    r: Runner,
    name: str,
    footprint: dict,
    rule: str,
    only: bool = False,
    reason: str = None,
    reasons: list = None,
    tail: str = None,
    **kwargs,
):
    """reason: a text some reason holds; reasons: the rule's exact reasons."""
    proc, verdict = r.run(name, plan_text(footprint=footprint, tail=tail), **kwargs)
    results = results_of(verdict)
    ok = proc.returncode == 1 and results.get(rule) == "hit"
    detail = f"exit {proc.returncode}, {rule} {results.get(rule)!r}: {reasons_of(verdict, rule)}"
    if ok and only:
        others = [k for k, v in results.items() if v == "hit" and k != rule]
        ok = not others
        detail = f"other hits {others}"
    if ok and reason is not None:
        ok = any(reason in x for x in reasons_of(verdict, rule))
        detail = f"no reason naming {reason!r}: {reasons_of(verdict, rule)}"
    if ok and reasons is not None:
        ok = reasons_of(verdict, rule) == reasons
        detail = f"reasons {reasons_of(verdict, rule)}, expected {reasons}"
    T.check(f"{name}: {rule} hit", ok, detail)
    return verdict


def expect_clean(r: Runner, name: str, footprint: dict, rules: list, tail: str = None, **kwargs):
    proc, verdict = r.run(name, plan_text(footprint=footprint, tail=tail), **kwargs)
    results = results_of(verdict)
    bad = [rule for rule in rules if results.get(rule) != "clean"]
    T.check(
        f"{name}: {', '.join(rules)} clean",
        proc.returncode in (0, 1) and not bad,
        f"not clean: {bad}: {[reasons_of(verdict, rule) for rule in bad]}",
    )
    return verdict


# --- check groups ---------------------------------------------------------


def check_config() -> None:
    config = yq_json(CONFIG)
    pipeline = config.get("pipeline") or {}
    T.check("config: no pipeline.approve_plan", "approve_plan" not in pipeline)
    plan = pipeline.get("plan") or {}
    T.check(
        "config: pipeline.plan.approval values",
        plan.get("approval") == EXPECTED_APPROVAL,
        json.dumps(plan.get("approval")),
    )
    T.check(
        "config: pipeline.non_production values",
        pipeline.get("non_production") == EXPECTED_NON_PRODUCTION,
        json.dumps(pipeline.get("non_production")),
    )


def check_clean_base(r: Runner) -> None:
    proc, verdict = r.run("clean base", plan_text())
    T.check(
        "clean base: exit 0, every rule clean",
        proc.returncode == 0
        and set(results_of(verdict).values()) == {"clean"}
        and len(results_of(verdict)) == len(RULES),
        proc.stdout,
    )
    proc, verdict = r.run("clean base with a TL;DR", plan_text(tldr=TLDR))
    T.check(
        "clean base with a TL;DR: exit 0, every rule clean",
        proc.returncode == 0
        and set(results_of(verdict).values()) == {"clean"}
        and len(results_of(verdict)) == len(RULES),
        proc.stdout,
    )
    proc, verdict = r.run("dangerously-auto mode", plan_text(), config="dangerously-auto", mode="dangerously-auto")
    T.check(
        "dangerously-auto mode: accepted, rules evaluated, mode recorded",
        proc.returncode == 0
        and len(results_of(verdict)) == len(RULES)
        and isinstance(verdict, dict)
        and verdict.get("mode") == "dangerously-auto",
        f"exit {proc.returncode}: {proc.stderr.strip()}",
    )
    T.check(
        "dangerously-auto mode: one warning on stderr, naming the key",
        proc.stderr.splitlines() == [f"warning: {mode_warning('pipeline.plan.approval.mode')}"],
        repr(proc.stderr),
    )
    proc, verdict = r.run("landing dangerously-auto", plan_text(), config="landing-dangerously-auto")
    T.check(
        "landing dangerously-auto: accepted, one warning naming pipeline.landing.mode",
        proc.returncode == 0
        and isinstance(verdict, dict)
        and proc.stderr.splitlines() == [f"warning: {mode_warning('pipeline.landing.mode')}"],
        f"exit {proc.returncode}: {proc.stderr!r}",
    )
    proc, verdict = r.run("shadow mode", plan_text())
    T.check("shadow mode: no warning", proc.returncode == 0 and proc.stderr == "", repr(proc.stderr))
    plan = r.sb.write_plan("human mode", plan_text())
    proc, verdict = r.sb.floor(["--plan", plan, "--components", "docs", "--base", r.commits["human"]])
    T.check(
        "human mode: the floor does not run: exit 2, no verdict, the reason",
        proc.returncode == 2
        and verdict is None
        and proc.stdout == ""
        and proc.stderr.strip() == f"{FLOOR_PREFIX}{HUMAN_REFUSED}",
        f"exit {proc.returncode}, verdict {'left' if verdict is not None else 'gone'}: {proc.stderr.strip()}",
    )


def check_single_rules(r: Runner, limits: dict) -> None:
    expect_hit(r, "CLAUDE.md", base(files=["CLAUDE.md"]), "require-human-paths", only=True, reason="CLAUDE.md")
    expect_hit(r, "agents.md", base(files=["agents.md"]), "require-human-paths", reason="AGENTS.md")
    human_rules = ["require-human-paths", "require-human-components"]
    expect_clean(r, "tests/e2e.rs", base(files=["tests/e2e.rs"]), human_rules, components="tooling")
    expect_clean(r, "xtask/src/main.rs", base(files=["xtask/src/main.rs"]), human_rules, components="tooling")
    expect_hit(
        r,
        ".github/workflows/ci.yml",
        base(files=[".github/workflows/ci.yml"]),
        "require-human-paths",
        reason=".github/workflows/**",
        components="tooling",
    )
    expect_clean(
        r,
        ".github/workflows/ci.yml component",
        base(files=[".github/workflows/ci.yml"]),
        ["require-human-components"],
        components="tooling",
    )
    expect_hit(r, "web/index.html", base(files=["web/index.html"]), "component-scope")
    expect_clean(r, "Cargo.toml", base(files=["Cargo.toml"]), ["component-scope", "no-component"])
    expect_clean(
        r,
        "crates/rules and crates/github",
        base(files=["crates/rules/src/lib.rs", "crates/github/src/lib.rs"]),
        ["no-component"],
    )
    scope_rules = ["component-scope", "no-component"]
    expect_clean(
        r, "crates/rules/src/lib.rs", base(files=["crates/rules/src/lib.rs"]), scope_rules, components="domain"
    )
    expect_clean(
        r, "crates/github/src/lib.rs", base(files=["crates/github/src/lib.rs"]), scope_rules, components="domain"
    )
    expect_clean(r, "LICENSE.md", base(files=["LICENSE.md"]), ["component-scope", "no-component"])
    expect_clean(
        r,
        "a path in either of two components",
        base(files=["crates/rules/src/lib.rs", "crates/runner/src/lib.rs"]),
        scope_rules,
        components="domain,runner",
    )
    expect_hit(
        r,
        "a path outside both of two components",
        base(files=["crates/rules/src/lib.rs", "web/index.html"]),
        "component-scope",
        reasons=["web/index.html is outside components domain, runner and shared"],
        components="domain,runner",
    )
    expect_hit(
        r,
        "web/index.html outside a single component",
        base(files=["web/index.html"]),
        "component-scope",
        reasons=["web/index.html is outside component docs and shared"],
    )
    expect_hit(
        r,
        "one of two components in require_human",
        base(files=["docs/a.md"]),
        "require-human-components",
        reasons=["the issue's component agents is in require_human.components"],
        components="docs,agents",
    )
    expect_hit(r, "unowned-root-file", base(files=["unowned-root-file"]), "no-component")

    def docs_files(n: int) -> list:
        return [f"docs/limit-{i}.md" for i in range(n)]

    n = limits["files"]
    expect_clean(r, f"files at {n}", base(files=docs_files(n)), ["limit-files"])
    expect_hit(r, f"files at {n + 1}", base(files=docs_files(n + 1)), "limit-files", only=True)
    n = limits["lines"]
    expect_clean(r, f"lines at {n}", base(estimated_lines=n), ["limit-lines"])
    expect_hit(r, f"lines at {n + 1}", base(estimated_lines=n + 1), "limit-lines", only=True)
    n = limits["new_files"]
    expect_clean(r, f"new files at {n}", base(files=docs_files(n), new_files=docs_files(n)), ["limit-new-files"])
    expect_hit(
        r,
        f"new files at {n + 1}",
        base(files=docs_files(n + 1), new_files=docs_files(n + 1)),
        "limit-new-files",
        only=True,
    )

    expect_hit(
        r,
        "external step",
        base(external_steps=["the maintainer flips a setting"]),
        "external-steps",
        only=True,
        reason="flips a setting",
    )
    expect_hit(
        r,
        "gate_changes entry",
        base(gate_changes=["whitespace: new base"]),
        "gate-changes",
        only=True,
        reason="whitespace: new base",
    )
    expect_hit(
        r,
        "render-agents.py",
        base(files=[".mintswarm/dogfood/render-agents.py"]),
        "gate-changes",
        reason="agents-drift",
        components="agents",
    )
    expect_hit(r, "config.yaml", base(files=[".mintswarm/config.yaml"]), "gate-changes", reason="pipeline.gates.run")
    expect_hit(
        r,
        ".GitHub/Workflows/CI.yml",
        base(files=[".GitHub/Workflows/CI.yml"]),
        "require-human-paths",
        reason=".github/workflows/**",
    )
    expect_hit(
        r, "Config.yaml case", base(files=[".MintSwarm/Config.yaml"]), "gate-changes", reason="pipeline.gates.run"
    )
    expect_hit(
        r,
        "Render-Agents.py case",
        base(files=[".mintswarm/dogfood/Render-Agents.py"]),
        "gate-changes",
        reason="agents-drift",
        components="agents",
    )
    expect_hit(
        r, "tests none", base(files=["web/index.html"]), "tests-none", only=True, components="web", config="untested"
    )
    expect_clean(r, "tests none, docs only", base(), ["tests-none"], config="untested")
    expect_hit(
        r,
        "tests none, docs and web",
        base(files=["CONTRIBUTING.md", "web/index.html"]),
        "tests-none",
        reasons=["pipeline.gates.tests is none and web/index.html is outside component docs"],
        components="web",
        config="untested",
    )
    expect_clean(r, "tests cargo", base(files=["web/index.html"]), ["tests-none"], components="web", config="tested")
    expect_hit(
        r,
        "a script after cd",
        base(files=["web/x.sh"]),
        "gate-changes",
        reason="web/x.sh is named by gate web-script",
        components="web",
        config="cd-gates",
    )
    expect_hit(
        r,
        "a script after two cds",
        base(files=["web/apps/y.sh"]),
        "gate-changes",
        reason="web/apps/y.sh is named by gate nested-script",
        components="web",
        config="cd-gates",
    )
    expect_clean(
        r, "a script beside the cd", base(files=["web/y.sh"]), ["gate-changes"], components="web", config="cd-gates"
    )
    expect_hit(
        r,
        "overridden assumption",
        base(overridden_assumptions=[{"assumption": "A1", "reason": "the analysis was wrong"}]),
        "overridden-assumptions",
        only=True,
        reason="A1",
    )


def eight_keys(production_lines: int, **changes) -> dict:
    """A footprint from the clean base with production_lines right after estimated_lines."""
    footprint = base(**changes)
    result = {}
    for key, value in footprint.items():
        result[key] = value
        if key == "estimated_lines":
            result["production_lines"] = production_lines
    return result


def check_production_lines(r: Runner, limits: dict) -> None:
    n = limits["lines"]
    split = ["docs/guide.md", "docs/fixtures/big.md"]
    expect_clean(r, "production lines at the limit", eight_keys(n, files=split, estimated_lines=2000), ["limit-lines"])
    expect_hit(
        r,
        "production lines one over",
        eight_keys(n + 1, files=split, estimated_lines=2000),
        "limit-lines",
        only=True,
        reasons=[f"production_lines is {n + 1}, over the limit of {n}"],
    )
    expect_clean(
        r,
        "no non-production file, production lines at the limit",
        eight_keys(n, estimated_lines=2000),
        ["limit-lines"],
    )
    expect_hit(
        r,
        "no non-production file, production lines one over",
        eight_keys(n + 1, estimated_lines=2000),
        "limit-lines",
        only=True,
        reasons=[f"production_lines is {n + 1}, over the limit of {n}"],
    )
    expect_hit(
        r,
        "no non-production file, production lines equal to estimated_lines",
        eight_keys(n + 1, estimated_lines=n + 1),
        "limit-lines",
        only=True,
        reasons=[f"lines is {n + 1}, over the limit of {n}"],
    )
    for label, value in (("above estimated_lines", 7), ("negative", -1), ("true", True)):
        proc, verdict = r.run(f"production_lines {label}", plan_text(footprint=eight_keys(value)))
        T.check(
            f"production_lines {label}: footprint hit",
            proc.returncode == 1
            and results_of(verdict).get("footprint") == "hit"
            and any("production_lines" in x for x in reasons_of(verdict, "footprint")),
            proc.stdout,
        )


MANIFEST = "docs/requirements.txt"


def screened_package(name: str, manifest: str = MANIFEST, **changes) -> dict:
    """A package as dependencies/screen.py records it, screened with no disqualifier unless changes say so."""
    package = {
        "name": name,
        "manifest": manifest,
        "ecosystem": None,
        "version": "1.2.3",
        "status": "screened",
        "reason": "",
        "disqualifiers": [],
        "size": {"download_bytes": 2048, "unpacked_bytes": "unavailable", "file_count": "unavailable"},
        "dependencies": {"direct": 2, "transitive": 5, "approximate": False, "lockfile": None},
        "author": {
            "publisher": "alice",
            "owners": ["alice"],
            "publisher_first_release": "2020-01-01",
            "previous_publisher": "alice",
            "publisher_changed": False,
        },
        "establishment": {
            "created": "2020-01-01",
            "age_days": 2000,
            "releases": 40,
            "downloads": 100000,
            "repository": "https://example.invalid/repo",
            "last_release": "2025-01-01",
        },
        "problems": {"advisories": [], "yanked": False, "deprecated": None, "typosquat_of": None},
    }
    package.update(changes)
    return package


def screen_record(packages: list = (), **changes) -> str:
    """The text of a screen record as dependencies/screen.py writes it."""
    record = {
        "tool": "dependency-screen",
        "version": 1,
        "mode": "plan",
        "date": "2026-01-01",
        "advisory_source": "osv",
        "packages": list(packages),
    }
    record.update(changes)
    return json.dumps(record, indent=2) + "\n"


def declared(*names: str, manifest: str = MANIFEST) -> list:
    return [{"name": name, "manifest": manifest} for name in names]


def check_dependency_screen(r: Runner, sb: Sandbox, commits: dict) -> None:
    rule = "dependency-screen"
    expect_clean(r, "no packages, no screen record", base(), [rule])
    expect_clean(r, "no packages, an empty screen record", base(), [rule], screen=screen_record())
    alarming = screened_package(
        "alarming",
        size={"download_bytes": 900 * 1024 * 1024, "unpacked_bytes": 2**31, "file_count": 50000},
        dependencies={"direct": 60, "transitive": 900, "approximate": True, "lockfile": None},
        author=dict(screened_package("x")["author"], previous_publisher="mallory", publisher_changed=True),
        establishment=dict(screened_package("x")["establishment"], age_days=1, releases=1),
    )
    verdict = expect_clean(
        r,
        "screened with alarming evidence and no disqualifier",
        base(new_dependencies=declared("alarming")),
        [rule],
        screen=screen_record([alarming]),
    )
    T.check(
        "screened with alarming evidence and no disqualifier: every rule clean",
        set(results_of(verdict).values()) == {"clean"},
        str({k: v for k, v in results_of(verdict).items() if v != "clean"}),
    )

    five = base(new_dependencies=declared(*(f"dep-{i}" for i in range(5))))
    proc, verdict = r.run(
        "five packages, all screened",
        plan_text(footprint=five),
        screen=screen_record([screened_package(f"dep-{i}") for i in range(5)]),
    )
    named = [x.get("rule") for x in verdict.get("rules", [])] + list(verdict.get("not_evaluated", []))
    T.check(
        "five packages, all screened: exit 0, no count rule, dependency-screen clean",
        proc.returncode == 0 and "limit-new-dependencies" not in named and results_of(verdict).get(rule) == "clean",
        proc.stdout,
    )

    one = base(new_dependencies=declared("pkg"))
    for disqualifier in ("advisory", "yanked", "deprecated", "typosquat"):
        expect_hit(
            r,
            f"the {disqualifier} disqualifier",
            one,
            rule,
            only=True,
            reasons=[f"pkg 1.2.3 ({MANIFEST}) is disqualified: {disqualifier}"],
            screen=screen_record([screened_package("pkg", disqualifiers=[disqualifier])]),
        )
    expect_hit(
        r,
        "two disqualifiers",
        one,
        rule,
        reasons=[
            f"pkg 1.2.3 ({MANIFEST}) is disqualified: advisory",
            f"pkg 1.2.3 ({MANIFEST}) is disqualified: yanked",
        ],
        screen=screen_record([screened_package("pkg", disqualifiers=["advisory", "yanked"])]),
    )
    unscreened = screened_package("pkg", version=None, status="unscreened", reason="crates.io: HTTP 503")
    expect_hit(
        r,
        "an unscreened package",
        one,
        rule,
        only=True,
        reasons=[f"pkg ({MANIFEST}) is unscreened: crates.io: HTTP 503"],
        screen=screen_record([unscreened]),
    )
    expect_hit(
        r,
        "packages and no screen record",
        base(new_dependencies=declared("a", "b")),
        rule,
        only=True,
        reasons=["2 declared packages and no screen record (--screen)"],
    )
    expect_hit(
        r,
        "a declared package the record does not list",
        base(new_dependencies=declared("a", "b")),
        rule,
        only=True,
        reasons=[f"b ({MANIFEST}) is declared but not screened: the screen record does not list it"],
        screen=screen_record([screened_package("a")]),
    )
    expect_hit(
        r,
        "a package in another manifest",
        one,
        rule,
        reasons=[
            "the screen record lists pkg (docs/other.txt), which the footprint does not declare: unbound",
            f"pkg ({MANIFEST}) is declared but not screened: the screen record does not list it",
        ],
        screen=screen_record([screened_package("pkg", manifest="docs/other.txt")]),
    )
    expect_hit(
        r,
        "a record package not declared",
        base(),
        rule,
        only=True,
        reasons=[f"the screen record lists extra ({MANIFEST}), which the footprint does not declare: unbound"],
        screen=screen_record([screened_package("extra")]),
    )
    expect_hit(
        r,
        "a package listed twice",
        one,
        rule,
        reasons=[f"the screen record lists pkg ({MANIFEST}), which the footprint does not declare: unbound"],
        screen=screen_record([screened_package("pkg"), screened_package("pkg")]),
    )
    package = screened_package("pkg")
    unusable = [
        ("not JSON", "{ not json\n", "the screen record is not strict JSON"),
        ("a duplicate key", '{"tool": "dependency-screen", "tool": "x"}\n', "the screen record is not strict JSON"),
        ("a list", "[]\n", "the screen record is not a JSON object"),
        ("another tool", screen_record([package], tool="other"), "the screen record's tool is not dependency-screen"),
        ("version true", screen_record([package], version=True), "the screen record's version is not 1"),
        ("version 2", screen_record([package], version=2), "the screen record's version is not 1"),
        ("mode review", screen_record([package], mode="review"), "the screen record's mode is not plan"),
        (
            "packages not a list",
            json.dumps(dict(json.loads(screen_record()), packages={})),
            "the screen record's packages is not a list",
        ),
        (
            "a package without a name",
            screen_record([dict(package, name=None)]),
            "a package of the screen record has no string name, manifest or reason",
        ),
        (
            "another status",
            screen_record([dict(package, status="clean")]),
            "a package of the screen record has a status other than screened or unscreened",
        ),
        (
            "an unknown disqualifier",
            screen_record([dict(package, disqualifiers=["unmaintained"])]),
            "a package of the screen record has disqualifiers that are not unique values of "
            "advisory, yanked, deprecated, typosquat",
        ),
        (
            "a repeated disqualifier",
            screen_record([dict(package, disqualifiers=["yanked", "yanked"])]),
            "a package of the screen record has disqualifiers that are not unique values of "
            "advisory, yanked, deprecated, typosquat",
        ),
    ]
    for label, text, reason in unusable:
        expect_hit(r, f"screen record {label}", one, rule, only=True, reasons=[reason], screen=text)
    expect_hit(
        r,
        "an unusable record without packages declared",
        base(),
        rule,
        only=True,
        reasons=["the screen record's mode is not plan"],
        screen=screen_record(mode="review"),
    )
    hostile = screened_package("pkg", disqualifiers=["typosquat"], version="1.0\n\n## Heading " + "x" * 300)
    verdict = expect_hit(r, "a multi-line version", one, rule, screen=screen_record([hostile]))
    reasons = reasons_of(verdict, rule)
    T.check(
        "a multi-line version: the reason is one line, the version cut to 200 characters",
        len(reasons) == 1 and "\n" not in reasons[0] and "1.0 ## Heading " in reasons[0] and len(reasons[0]) < 300,
        repr(reasons),
    )

    proc, verdict = r.run(
        "a footprint hit with a screen record",
        plan_text(section="", opener="Nothing here.", block="", closer="\n"),
        screen=screen_record([screened_package("pkg", disqualifiers=["advisory"])]),
    )
    T.check(
        "a footprint hit with a screen record: dependency-screen not evaluated",
        proc.returncode == 1
        and isinstance(verdict, dict)
        and rule in verdict.get("not_evaluated", [])
        and rule not in results_of(verdict),
        proc.stdout,
    )


def check_component_limits(r: Runner, limits: dict) -> None:
    config = "component-limits"
    tooling = ["xtask/src/main.rs"]
    expect_clean(r, "docs override at 350", base(estimated_lines=350), ["limit-lines"], config=config)
    expect_hit(
        r,
        "docs override at 401",
        base(estimated_lines=401),
        "limit-lines",
        only=True,
        reasons=["lines is 401, over the limit of 400 (limits_by_component.docs)"],
        config=config,
    )
    expect_hit(
        r,
        f"tooling default at {limits['lines'] + 1}",
        base(files=tooling, estimated_lines=limits["lines"] + 1),
        "limit-lines",
        reasons=[f"lines is {limits['lines'] + 1}, over the limit of {limits['lines']}"],
        components="tooling",
        config=config,
    )
    n = limits["files"]
    docs = [f"docs/limit-{i}.md" for i in range(n + 1)]
    expect_clean(r, f"docs override, files at {n}", base(files=docs[:n]), ["limit-files"], config=config)
    expect_hit(
        r,
        f"docs override, files at {n + 1}",
        base(files=docs),
        "limit-files",
        only=True,
        reasons=[f"files is {n + 1}, over the limit of {n}"],
        config=config,
    )
    both = ["docs/a.md", "web/index.html"]
    expect_clean(
        r,
        "docs and web at 500",
        base(files=both, estimated_lines=500),
        ["limit-lines"],
        components="docs,web",
        config=config,
    )
    expect_hit(
        r,
        "docs and web at 501",
        base(files=both, estimated_lines=501),
        "limit-lines",
        reasons=["lines is 501, over the limit of 500 (limits_by_component.web)"],
        components="docs,web",
        config=config,
    )
    expect_hit(
        r,
        "web and docs at 501",
        base(files=both, estimated_lines=501),
        "limit-lines",
        reasons=["lines is 501, over the limit of 500 (limits_by_component.web)"],
        components="web,docs",
        config=config,
    )
    twelve = [f"docs/limit-{i}.md" for i in range(11)] + ["web/index.html"]
    expect_clean(
        r, "docs and web, files at 12", base(files=twelve), ["limit-files"], components="docs,web", config=config
    )
    expect_hit(
        r,
        "docs and tooling, flat files at 11",
        base(files=[f"docs/limit-{i}.md" for i in range(10)] + tooling),
        "limit-files",
        reasons=[f"files is 11, over the limit of {n}"],
        components="docs,tooling",
        config=config,
    )
    for names, source in (("docs,cli", "docs"), ("cli,docs", "cli")):
        expect_hit(
            r,
            f"{names} tied at 401",
            base(files=["docs/a.md", "crates/cli/src/main.rs"], estimated_lines=401),
            "limit-lines",
            reasons=[f"lines is 401, over the limit of 400 (limits_by_component.{source})"],
            components=names,
            config=config,
        )


def unusable_footprints() -> list:
    block = footprint_block(CLEAN_BASE)
    second = "\n```json\n{}\n```\n"
    cases = [
        ("no footprint section", plan_text(section="", opener="Nothing here.", block="", closer="\n")),
        ("two footprint sections", plan_text(after="\n## Footprint\n\nAgain.\n")),
        ("footprint after notes", plan_text(between="## Notes\n\nA note.\n\n")),
        ("prose in the section", plan_text(section="## Footprint\n\nSome prose.\n\n")),
        ("no closing fence", plan_text(closer="")),
        ("second json fence", plan_text(approach=second)),
        ("opener with trailing text", plan_text(opener="```json footprint")),
        ("text after the block", plan_text(after="\nTrailing prose.\n")),
        ("invalid json", plan_text(block="{ not json")),
        (
            "trailing comma",
            plan_text(block=replaced(block, '"overridden_assumptions": []', '"overridden_assumptions": [],')),
        ),
        (
            "duplicate key",
            plan_text(
                block=replaced(block, '"estimated_lines": 6,', '"estimated_lines": 6,\n    "estimated_lines": 6,')
            ),
        ),
        ("NaN", plan_text(block=replaced(block, '"estimated_lines": 6', '"estimated_lines": NaN'))),
        ("extra data", plan_text(block=block + "\n[]")),
        ("control character", plan_text(block=replaced(block, '"files"', '"fi\tles"'))),
        ("double comma", plan_text(block=replaced(block, '"external_steps": []', '"external_steps": ["x",,]'))),
        ("nested too deep", plan_text(block=replaced(block, '"external_steps": []', f'"external_steps": {DEEP}'))),
        ("fault before deep nesting", plan_text(block=replaced(block, '"external_steps": []', BEFORE_DEEP))),
        ("fault after deep nesting", plan_text(block=replaced(block, '"external_steps": []', AFTER_DEEP))),
        ("number before deep nesting", plan_text(block=replaced(block, '"external_steps": []', DIGIT_DEEP))),
        ("bad unicode escape", plan_text(block=replaced(block, '"files"', BAD_ESCAPE))),
        ("integer out of range", plan_text(footprint=base(estimated_lines=10**25))),
        ("integer past the digit limit", plan_text(block=replaced(block, '"estimated_lines": 6', LONG_INTEGER))),
    ]
    reordered = {"new_files": CLEAN_BASE["new_files"], **{k: v for k, v in CLEAN_BASE.items() if k != "new_files"}}
    missing = {k: v for k, v in CLEAN_BASE.items() if k != "gate_changes"}
    cases += [
        ("keys out of order", plan_text(footprint=reordered)),
        ("missing key", plan_text(footprint=missing)),
        ("extra key", plan_text(footprint=base(notes=[]))),
        ("null field", plan_text(footprint=base(external_steps=None))),
        ("estimated_lines true", plan_text(footprint=base(estimated_lines=True))),
        ("estimated_lines -1", plan_text(footprint=base(estimated_lines=-1))),
        ("repeated value", plan_text(footprint=base(files=["CONTRIBUTING.md", "CONTRIBUTING.md"]))),
        ("new file not in files", plan_text(footprint=base(new_files=["docs/new.md"]))),
        ("files empty", plan_text(footprint=base(files=[], estimated_lines=250))),
        (
            "dependency extra key",
            plan_text(
                footprint=base(new_dependencies=[{"name": "x", "manifest": "docs/requirements.txt", "version": "1"}])
            ),
        ),
        ("top level extra key", plan_text(block=json.dumps({"footprint": CLEAN_BASE, "more": 1}, indent=2))),
    ]
    for path in [
        "./a.md",
        "docs/../AGENTS.md",
        "/abs.md",
        "docs//a.md",
        "docs\\a.md",
        "docs/*.md",
        "docs/",
        ".mintswarm/job/x.md",
        ".MintSwarm/Job/x.md",
    ]:
        cases.append((f"path {path}", plan_text(footprint=base(files=[path]))))
    cases.append(
        (
            "manifest ../x",
            plan_text(footprint=base(new_dependencies=[{"name": "x", "manifest": "../requirements.txt"}])),
        )
    )
    return cases


# Nested deeper than 512 inside the footprint's two objects: the 511th `[` is the 513th container.
DEEP = "[" * 600 + "]" * 600
# A syntax error before the deep part: the first error is the one reported.
BEFORE_DEEP = f'"external_steps": [x, {DEEP}]'
# A syntax error after the deep part: rules::json stops at the deep part first.
AFTER_DEEP = f'"external_steps": [{DEEP}, x]'
# A number right before the 513th container, which stands where no value may: a syntax error at it.
DIGIT_DEEP = '"external_steps": ' + "[" * 510 + "1" + "[" * 10 + "]" * 10 + "]" * 510
# A \u escape with a non-hex digit, reported at its `u`.
BAD_ESCAPE = '"fi\\u12xles"'
# More digits than Python's int() reads by default.
LONG_INTEGER = '"estimated_lines": ' + "9" * 5000


def position(text: str, needle: str, offset: int = 0) -> str:
    """`line L column C` of the character offset characters into the first needle in text, both 1-based."""
    at = text.index(needle) + offset
    return f"line {text.count(chr(10), 0, at) + 1} column {at - (text.rfind(chr(10), 0, at) + 1) + 1}"


def footprint_json_reasons() -> dict:
    """The exact `footprint` reason of each footprint case that is not strict JSON, by case name."""
    block = footprint_block(CLEAN_BASE)
    trailing = replaced(block, '"overridden_assumptions": []', '"overridden_assumptions": [],')
    control = replaced(block, '"files"', '"fi\tles"')
    double = replaced(block, '"external_steps": []', '"external_steps": ["x",,]')
    deep = replaced(block, '"external_steps": []', f'"external_steps": {DEEP}')
    prefix = "the footprint is not strict JSON: "
    return {
        "invalid json": prefix + "not valid JSON: line 1 column 3",
        "trailing comma": prefix + "not valid JSON: " + position(trailing, '"overridden_assumptions": [],', 28),
        "duplicate key": prefix + "duplicate key 'estimated_lines'",
        "NaN": prefix + "NaN is not allowed",
        "extra data": prefix + f"not valid JSON: line {block.count(chr(10)) + 2} column 1",
        "control character": prefix + "not valid JSON: " + position(control, "\t"),
        "double comma": prefix + "not valid JSON: " + position(double, '["x",,]', 5),
        "nested too deep": prefix + "nested deeper than 512: " + position(deep, '"external_steps": [', 18 + 510),
        "fault before deep nesting": prefix
        + "not valid JSON: "
        + position(replaced(block, '"external_steps": []', BEFORE_DEEP), '"external_steps": [x', 19),
        "fault after deep nesting": prefix
        + "nested deeper than 512: "
        + position(replaced(block, '"external_steps": []', AFTER_DEEP), '"external_steps": [', 19 + 509),
        "number before deep nesting": prefix
        + "not valid JSON: "
        + position(replaced(block, '"external_steps": []', DIGIT_DEEP), '"external_steps": ', 18 + 510 + 1),
        "bad unicode escape": prefix
        + "not valid JSON: "
        + position(replaced(block, '"files"', BAD_ESCAPE), BAD_ESCAPE, 4),
        "integer out of range": prefix + "an integer is out of range",
        "integer past the digit limit": prefix + "an integer is out of range",
    }


def check_unusable_footprints(r: Runner) -> None:
    # An unclosed fence runs to the end of the plan, so Verification is inside it.
    fenced = {"no closing fence": {"acceptance-criteria"}}
    reasons = footprint_json_reasons()
    for name, text in unusable_footprints():
        proc, verdict = r.run(name, text)
        hits = fenced.get(name, set())
        expected = {"footprint": "hit", **{rule: "hit" if rule in hits else "clean" for rule in DOCUMENT_RULES}}
        ok = (
            proc.returncode == 1 and results_of(verdict) == expected and verdict.get("not_evaluated") == FOOTPRINT_RULES
        )
        label = ", ".join(sorted(hits)) + " hit" if hits else "clean"
        T.check(
            f"{name}: footprint hit, footprint rules not evaluated, document rules {label}",
            ok,
            f"exit {proc.returncode}: {proc.stdout.strip()} {proc.stderr.strip()}",
        )
        if name in reasons:
            T.check(
                f"{name}: the reason",
                reasons_of(verdict, "footprint") == [reasons[name]],
                str(reasons_of(verdict, "footprint")),
            )


def check_base_ref(r: Runner, sb: Sandbox) -> None:
    worktree = json.loads((sb.repo / CONFIG_PATH).read_text(encoding="utf-8"))
    T.check(
        "base ref: the worktree config drops the github path",
        ".mintswarm/dogfood/github/**" not in worktree["pipeline"]["plan"]["approval"]["require_human"]["paths"],
    )
    footprint = base(files=[".mintswarm/dogfood/github/push.sh"])
    proc, verdict = r.run(
        "base ref: --base base",
        plan_text(footprint=footprint),
        components="agents",
        ref="base",
        commit=r.commits["real"],
    )
    T.check(
        "base ref: --base base gives require-human-paths a hit",
        results_of(verdict).get("require-human-paths") == "hit"
        and any(".mintswarm/dogfood/github/**" in x for x in reasons_of(verdict, "require-human-paths")),
        proc.stdout,
    )
    proc, verdict = r.run(
        "base ref: --base HEAD",
        plan_text(footprint=footprint),
        components="agents",
        ref="HEAD",
        commit=r.commits["dropped"],
    )
    T.check(
        "base ref: --base HEAD gives require-human-paths clean",
        results_of(verdict).get("require-human-paths") == "clean",
        proc.stdout,
    )


def check_historic(r: Runner) -> None:
    fixture_reasons = {
        "plan-9.md": ("require-human-components", "the issue's component agents"),
        "plan-12.md": ("require-human-components", "the issue's component agents"),
        "plan-14.md": ("require-human-paths", ".mintswarm/dogfood/github/**"),
        "plan-19.md": ("external-steps", "Code Owner review"),
        "plan-10.md": ("require-human-paths", "AGENTS.md"),
    }
    cases = [(fixture, component, hits, "real") for fixture, (component, hits) in HISTORIC.items()]
    # At `nodocs` no commit is scoped (docs) yet, so a docs issue is the first of its kind.
    cases += [
        ("plan-20.md", "docs", {"first-of-kind"}, "nodocs"),
        ("plan-10.md", "docs", {"require-human-paths", "first-of-kind"}, "nodocs"),
    ]
    for fixture, component, hits, config in cases:
        name = f"fixture {fixture}" + (f" at {config}" if config != "real" else "")
        proc, verdict = r.run(name, historic(fixture), components=component, config=config)
        expected = {rule: ("hit" if rule in hits else "clean") for rule in RULES}
        got = results_of(verdict)
        diff = {k: got.get(k) for k in RULES if got.get(k) != expected[k]}
        T.check(
            f"{name}: the {len(RULES)} expected results",
            got == expected and proc.returncode == (1 if hits else 0),
            f"exit {proc.returncode}, differs on {diff}",
        )
        if fixture in fixture_reasons:
            rule, text = fixture_reasons[fixture]
            T.check(
                f"{name}: {rule} names {text!r}",
                any(text in x for x in reasons_of(verdict, rule)),
                str(reasons_of(verdict, rule)),
            )
        if "first-of-kind" in hits:
            T.check(
                f"{name}: first-of-kind names the component",
                any("scoped (docs)" in x for x in reasons_of(verdict, "first-of-kind")),
                str(reasons_of(verdict, "first-of-kind")),
            )


# The data keys of a generated analysis frontmatter, after its header.
ANALYSIS_DATA = [
    'split: {proposed: false, reason: none, components: [docs], finding: ""}',
    "size: {value: M, reasons: [A generated case.]}",
    "short_title: Selftest case",
]


def related_lines(rows) -> list:
    """The `related` key of a frontmatter, one row per (item, relation) pair; None leaves the key out."""
    if rows is None:
        return []
    if not rows:
        return ["related: []"]
    return ["related:"] + [
        f"  - {{item: {json.dumps(item)}, relation: {relation}, evidence: A generated case.}}"
        for item, relation in rows
    ]


def frontmatter(kind: str, questions: list, related=None) -> str:
    """A frontmatter that opens a `kind` document, with one question per (kind, question) pair, for an analysis
    its split, size and short title, and the related rows when given."""
    status = "complete" if all(k == "assumption" for k, _ in questions) else "needs_input"
    lines = ["---", f"status: {status}", f"artefact: {kind}", "questions:" if questions else "questions: []"]
    for i, (k, question) in enumerate(questions, 1):
        lines += [f"  - id: q{i}", f"    kind: {k}", f"    question: {json.dumps(question)}"]
        lines += ["    why: A generated case.", "    shape: yes_no"]
        if k != "must_decide":
            lines += ["    recommendation: {choice: [yes], reason: A generated case.}"]
    data = ANALYSIS_DATA if kind == "analysis" else []
    return "\n".join(lines + ['reason: ""', *data, *related_lines(related), "---", ""])


def check_blocking_questions(r: Runner) -> None:
    """The questions come from the result record, or else the frontmatter header; prose is never read."""
    rule = "blocking-questions"
    each_kind = [("must_decide", "Which component owns it?"), ("recommended", "Is one PR enough?")]
    each_kind.append(("assumption", "Is the order free?"))
    hits = [
        "blocking question (must_decide): Which component owns it?",
        "blocking question (recommended): Is one PR enough?",
    ]
    prose = "- **Must decide:** Which component owns it?\n- **Recommended:** Is one PR enough? → Yes.\n"
    expect_hit(
        r,
        "record with each kind in the analysis",
        base(),
        rule,
        only=True,
        reasons=[f"analysis: {hit}" for hit in hits],
        analysis=analysis_document(),
        analysis_record=result_record(each_kind),
    )
    expect_hit(
        r,
        "record with each kind in the plan",
        base(),
        rule,
        only=True,
        reasons=[f"plan: {hit}" for hit in hits],
        plan_record=result_record(each_kind),
    )
    expect_hit(
        r,
        "record question past a long text",
        base(),
        rule,
        only=True,
        reasons=["analysis: blocking question (must_decide): " + "x" * 200],
        analysis_record=result_record([("must_decide", "x" * 300)]),
    )
    assumptions = result_record([("assumption", "Is the order free?"), ("assumption", "Is the name free?")])
    expect_clean(r, "record of assumptions only", base(), [rule], analysis_record=assumptions, plan_record=assumptions)
    expect_clean(
        r,
        "a record decides, whatever the prose holds",
        base(),
        [rule],
        tail=plan_tail(questions=prose),
        analysis=analysis_document(prose),
    )
    fronted = frontmatter("analysis", each_kind) + analysis_document(prose)
    expect_hit(
        r,
        "frontmatter with each kind in the analysis, no record",
        base(),
        rule,
        only=True,
        reasons=[f"analysis: {hit}" for hit in hits],
        analysis=fronted,
        analysis_record=None,
    )
    proc, verdict = r.run(
        "frontmatter with each kind in the plan, no record",
        frontmatter("plan", each_kind) + plan_text(),
        plan_record=None,
    )
    T.check(
        "frontmatter with each kind in the plan, no record: the plan's questions are the hits",
        reasons_of(verdict, rule) == [f"plan: {hit}" for hit in hits],
        str(reasons_of(verdict, rule)),
    )
    expect_clean(
        r,
        "frontmatter of assumptions only, no record",
        base(),
        [rule],
        analysis=frontmatter("analysis", [("assumption", "Is the order free?")]) + analysis_document(prose),
        analysis_record=None,
    )
    for label, document, reason in (
        ("no frontmatter", analysis_document(prose), "analysis: no result record and no frontmatter"),
        (
            "an unclosed frontmatter",
            "---\nstatus: complete\n" + analysis_document(),
            "analysis: the frontmatter is not usable",
        ),
        (
            "a frontmatter that is a list",
            "---\n- a\n---\n" + analysis_document(),
            "analysis: the frontmatter is not usable",
        ),
        ("an empty frontmatter", "---\n---\n" + analysis_document(), "analysis: the frontmatter is not usable"),
        (
            "a frontmatter with a key its schema does not know",
            frontmatter("analysis", []).replace('reason: ""', 'reason: ""\nbogus: 1') + analysis_document(),
            "analysis: the frontmatter is not usable",
        ),
        (
            "a question of an unknown kind",
            frontmatter("analysis", [("assumption", "Is it?")]).replace("kind: assumption", "kind: blocking")
            + analysis_document(),
            "analysis: the frontmatter is not usable",
        ),
    ):
        expect_hit(
            r,
            f"{label}, no record",
            base(),
            rule,
            only=True,
            reasons=[reason],
            analysis=document,
            analysis_record=None,
        )
    expect_hit(r, "no --analysis", base(), rule, only=True, reasons=["no analysis given (--analysis)"], analysis=None)
    question = {"id": "q1", "kind": "assumption", "question": "Is the order free?"}
    for cause, record in (
        ("it is not strict JSON", '{"questions": ['),
        ("it is not strict JSON", '{"questions": [], "questions": []}'),
        ("it is not strict JSON", '{"questions": [], "n": NaN}'),
        ("it is not a JSON object", "[]"),
        ("its questions is not a list", '{"status": "complete"}'),
        ("its questions is not a list", '{"questions": {}}'),
        ("a question is not a JSON object", '{"questions": ["Is the order free?"]}'),
        (
            "a question's kind is not must_decide, recommended or assumption",
            json.dumps({"questions": [dict(question, kind="blocking")]}),
        ),
        ("a question's question is not a string", json.dumps({"questions": [dict(question, question=None)]})),
    ):
        expect_hit(
            r,
            f"unusable record: {cause}: {record[:24]}",
            base(),
            rule,
            only=True,
            reasons=[f"analysis: the result record is not usable: {cause}"],
            analysis_record=record,
        )
    r.sb.in_series("related-", check_related_questions, r)


def related_plan(questions: list, related) -> str:
    """A plan with a frontmatter holding questions and related rows, as check_related_questions runs it."""
    return frontmatter("plan", questions, related) + plan_text()


def check_related_questions(r: Runner) -> None:
    """A duplicate or contradicts row of the plan's related list that no must_decide question names is a
    blocking-questions reason; the questions come from the record, or else the frontmatter."""
    rule = "blocking-questions"
    unnamed = "plan: duplicate #12: no must_decide question names it"
    for label, questions, related, record, reasons in (
        ("a duplicate row without a question, no record", [], [("#12", "duplicate")], None, [unnamed]),
        ("a duplicate row without a question, with a record", [], [("#12", "duplicate")], DEFAULT, [unnamed]),
        (
            "a contradicts row its record's must_decide question names",
            [],
            [("#3", "overlaps"), ("#12", "contradicts")],
            result_record([("must_decide", "Does this replace #12?")]),
            ["plan: blocking question (must_decide): Does this replace #12?"],
        ),
        (
            "a duplicate row its frontmatter's must_decide question names",
            [("must_decide", "Is (#12) the same change?")],
            [("#12", "duplicate")],
            None,
            ["plan: blocking question (must_decide): Is (#12) the same change?"],
        ),
        (
            "a duplicate row named only as #123",
            [("must_decide", "Is #123 the same change?")],
            [("#12", "duplicate"), ("owner/repo#7", "contradicts")],
            None,
            [
                "plan: blocking question (must_decide): Is #123 the same change?",
                unnamed,
                "plan: contradicts owner/repo#7: no must_decide question names it",
            ],
        ),
        (
            "a duplicate row an assumption names",
            [("assumption", "Is #12 the same change?")],
            [("#12", "duplicate")],
            None,
            [unnamed],
        ),
        (
            "a duplicate row a recommended question names",
            [("recommended", "Is #12 the same change?")],
            [("#12", "duplicate")],
            None,
            ["plan: blocking question (recommended): Is #12 the same change?", unnamed],
        ),
        (
            "rows that do not stop",
            [],
            [("#3", "overlaps"), ("#4", "depends_on"), ("#5", "blocks"), ("#6", "supersedes")],
            None,
            [],
        ),
    ):
        proc, verdict = r.run(label, related_plan(questions, related), plan_record=record)
        others = [k for k, v in results_of(verdict).items() if v == "hit" and k != rule]
        T.check(
            f"{label}: the {rule} reasons",
            proc.returncode == (1 if reasons else 0) and reasons_of(verdict, rule) == reasons and not others,
            f"exit {proc.returncode}, other hits {others}: {reasons_of(verdict, rule)}",
        )
    proc, verdict = r.run(
        "an unclosed plan frontmatter, with a record", "---\nstatus: complete\n" + plan_text(), plan_record=DEFAULT
    )
    T.check(
        "an unclosed plan frontmatter, with a record: the frontmatter is not usable",
        reasons_of(verdict, rule) == ["plan: the frontmatter is not usable"],
        str(reasons_of(verdict, rule)),
    )
    _, clean = r.run("clean base for the related list", plan_text())
    for label, related in (("related: [] in the plan", []), ("no related key in the plan", None)):
        proc, verdict = r.run(label, related_plan([], related), plan_record=DEFAULT)
        T.check(
            f"{label}: exit 0 and the clean base's rules",
            proc.returncode == 0
            and isinstance(verdict, dict)
            and isinstance(clean, dict)
            and verdict.get("rules") == clean.get("rules"),
            f"exit {proc.returncode}: {proc.stdout}",
        )


def check_acceptance_criteria(r: Runner) -> None:
    rule = "acceptance-criteria"
    escaped = [c.replace("|", "\\|") for c in CRITERIA]
    expect_hit(
        r,
        "criterion dropped",
        base(),
        rule,
        only=True,
        reasons=[f"the Verification table lacks the criterion: {CRITERIA[1]}"],
        tail=plan_tail(rows=[escaped[0], escaped[2]]),
    )
    expect_hit(
        r,
        "criterion added",
        base(),
        rule,
        only=True,
        reasons=["the Verification table has a row that is not a criterion of the issue: An extra row."],
        tail=plan_tail(rows=escaped + ["An extra row."]),
    )
    reworded = "A reason names the criterion it concerns."
    expect_hit(
        r,
        "criterion reworded",
        base(),
        rule,
        only=True,
        reasons=[
            f"the Verification table lacks the criterion: {CRITERIA[1]}",
            f"the Verification table has a row that is not a criterion of the issue: {reworded}",
        ],
        tail=plan_tail(rows=[escaped[0], reworded, escaped[2]]),
    )
    expect_hit(
        r,
        "criterion repeated",
        base(),
        rule,
        only=True,
        reason=f"not a criterion of the issue: {CRITERIA[0]}",
        tail=plan_tail(rows=escaped + escaped[:1]),
    )
    expect_hit(
        r,
        "issue without criteria",
        base(),
        rule,
        only=True,
        reason="holds no criteria",
        issue=issue_document(criteria="The plan should be good.\n"),
    )
    expect_hit(
        r,
        "issue without the criteria section",
        base(),
        rule,
        reason="no '## Acceptance criteria' section",
        issue=issue_document().replace("## Acceptance criteria", "## Done when"),
    )
    expect_hit(
        r,
        "two Verification sections",
        base(),
        rule,
        only=True,
        reason="2 '## Verification' sections",
        tail=plan_tail().replace("\n## Questions", "\n## Verification\n\nAgain.\n\n## Questions"),
    )
    expect_hit(
        r,
        "Verification without a table",
        base(),
        rule,
        only=True,
        reason="does not start with a table",
        tail=plan_tail().replace("| --- | --- |\n", ""),
    )
    expect_hit(
        r, "no --issue-document", base(), rule, reasons=["no issue document given (--issue-document)"], issue=None
    )
    spaced = ["  The floor reads  the issue\tdocument and the analysis.   ", escaped[1], escaped[2]]
    expect_clean(r, "criteria differing in whitespace", base(), [rule], tail=plan_tail(rows=spaced))
    wrapped = (
        f"1. {CRITERIA[0][:20]}\n   {CRITERIA[0][20:]}\n2. {CRITERIA[1]}\n"
        f"3. {CRITERIA[2][:10]}\n{CRITERIA[2][10:]}\n\nProse after the list.\n"
    )
    expect_clean(r, "wrapped issue criteria", base(), [rule], issue=issue_document(criteria=wrapped))
    paragraphs = (
        f"1. {CRITERIA[0]}\n\n   It reads them as UTF-8.\n\n2. {CRITERIA[1]}\n"
        f"3. {CRITERIA[2]}\n\nProse after the list.\n"
    )
    expect_hit(
        r,
        "criterion's later paragraph left out",
        base(),
        rule,
        only=True,
        reason=f"lacks the criterion: {CRITERIA[0]} It reads them as UTF-8.",
        issue=issue_document(criteria=paragraphs),
    )
    expect_clean(
        r,
        "criterion's later paragraph quoted",
        base(),
        [rule],
        issue=issue_document(criteria=paragraphs),
        tail=plan_tail(rows=[f"{CRITERIA[0]} It reads them as UTF-8.", *escaped[1:]]),
    )
    expect_clean(r, "escaped bar", base(), [rule], tail=plan_tail(rows=escaped))
    markers = f"Done when:\n\n- [ ] {CRITERIA[0]}\n* [x] {CRITERIA[1]}\n" f"1) {CRITERIA[2]}\n"
    expect_clean(r, "list markers and task boxes", base(), [rule], issue=issue_document(criteria=markers))
    expect_clean(r, "rows reordered", base(), [rule], tail=plan_tail(rows=list(reversed(escaped))))
    expect_clean(r, "decoy criteria in comments", base(), [rule], issue=issue_document())
    expect_clean(r, "CRLF issue document", base(), [rule], issue=issue_document().replace("\n", "\r\n"))


def check_first_of_kind(r: Runner) -> None:
    rule = "first-of-kind"
    for component, files in (
        ("cli", ["crates/cli/src/main.rs"]),
        ("runner", ["crates/runner/src/lib.rs"]),
        ("domain", ["crates/domain/src/lib.rs"]),
    ):
        expect_hit(
            r,
            f"first {component} job",
            base(files=files),
            rule,
            components=component,
            reasons=[f"first of its kind: no commit reachable from the base commit has a subject scoped ({component})"],
        )
    expect_clean(
        r, "core job after a multi-scope commit", base(files=["crates/core/src/lib.rs"]), [rule], components="core"
    )
    expect_clean(
        r,
        "core and web job after a multi-scope commit",
        base(files=["crates/core/src/lib.rs", "web/index.html"]),
        [rule],
        components="core,web",
    )
    expect_hit(
        r,
        "core and cli job, cli unscoped",
        base(files=["crates/core/src/lib.rs", "crates/cli/src/main.rs"]),
        rule,
        components="core,cli",
        reasons=["first of its kind: no commit reachable from the base commit has a subject scoped (cli)"],
    )
    expect_hit(
        r,
        "cli and runner job, both unscoped",
        base(files=["crates/cli/src/main.rs", "crates/runner/src/lib.rs"]),
        rule,
        components="cli,runner",
        reasons=[
            "first of its kind: no commit reachable from the base commit has a subject scoped (cli)",
            "first of its kind: no commit reachable from the base commit has a subject scoped (runner)",
        ],
    )
    expect_clean(
        r,
        "docs and web job, header in another order",
        base(files=["docs/a.md", "web/index.html"]),
        [rule],
        components="docs,web",
        issue=issue_document(components="web,docs"),
    )
    expect_clean(
        r,
        "cli job after a cli commit",
        base(files=["crates/cli/src/main.rs"]),
        [rule],
        components="cli",
        config="dropped",
    )
    expect_clean(r, "api job after a breaking api commit", base(files=["api/jobs.proto"]), [rule], components="api")
    expect_clean(r, "docs job after a docs commit", base(), [rule])
    expect_hit(
        r,
        "issue kind plan",
        base(),
        rule,
        only=True,
        reasons=["the issue's kind is 'plan', not implementation"],
        issue=issue_document(kind="plan"),
    )
    expect_hit(
        r,
        "issue component differs",
        base(),
        rule,
        reasons=["the issue's components are 'web', not --components docs"],
        issue=issue_document(components="web"),
    )
    expect_hit(
        r,
        "issue components differ",
        base(files=["docs/a.md", "web/index.html"]),
        rule,
        only=True,
        reasons=["the issue's components are 'docs', not --components docs,web"],
        components="docs,web",
        issue=issue_document(components="docs"),
    )
    expect_hit(
        r,
        "issue with an extra component",
        base(),
        rule,
        only=True,
        reasons=["the issue's components are 'docs, web', not --components docs"],
        issue=issue_document(components="docs,web"),
    )
    expect_hit(
        r,
        "issue with the old component line",
        base(),
        rule,
        only=True,
        reasons=["the issue document's header has 0 '- **Components:**' lines, expected 1"],
        issue=issue_document(header="- **Kind:** implementation\n- **Component:** docs\n"),
    )
    header = "- **Kind:** implementation\n- **Kind:** implementation\n- **Components:** docs\n"
    expect_hit(
        r,
        "issue kind twice",
        base(),
        rule,
        only=True,
        reasons=["the issue document's header has 2 '- **Kind:**' lines, expected 1"],
        issue=issue_document(header=header),
    )
    expect_hit(
        r,
        "issue without a components line",
        base(),
        rule,
        only=True,
        reasons=["the issue document's header has 0 '- **Components:**' lines, expected 1"],
        issue=issue_document(header="- **Kind:** implementation\n"),
    )
    expect_hit(
        r,
        "no --issue-document for first-of-kind",
        base(),
        rule,
        reasons=["no issue document given (--issue-document)"],
        issue=None,
    )


def check_unusable_input(sb: Sandbox, commits: dict) -> None:
    good = sb.write_plan("good", plan_text())
    not_utf8 = sb.write_plan("not utf-8", b"# Plan\n\n\xff\xfe\n")
    real = commits["real"]
    cases = [
        ("no arguments", []),
        ("unknown argument", ["--plan", good, "--components", "docs", "--base", real, "--extra", "x"]),
        ("argument twice", ["--plan", good, "--plan", good, "--components", "docs", "--base", real]),
        ("missing value", ["--plan", good, "--components", "docs", "--base"]),
        ("base starting with -", ["--plan", good, "--components", "docs", "--base", "-HEAD"]),
        ("missing plan", ["--plan", "cases/missing.md", "--components", "docs", "--base", real]),
        ("plan not UTF-8", ["--plan", not_utf8, "--components", "docs", "--base", real]),
        ("unresolvable base", ["--plan", good, "--components", "docs", "--base", "no-such-ref"]),
        ("base without config", ["--plan", good, "--components", "docs", "--base", commits["noconfig"]]),
        ("unknown component", ["--plan", good, "--components", "nope", "--base", real]),
        ("empty component name", ["--plan", good, "--components", "docs,", "--base", real]),
        ("leading empty component name", ["--plan", good, "--components", ",docs", "--base", real]),
        ("repeated component name", ["--plan", good, "--components", "docs,docs", "--base", real]),
        ("unknown second component", ["--plan", good, "--components", "docs,nope", "--base", real]),
    ]
    for variant in (
        "no-plan-approval",
        "old-shape",
        "unknown-key",
        "mode-sometimes",
        "mode-always",
        "mode-never",
        "limit-negative",
        "limit-true",
        "undefined-component",
        "missing-limit",
        *MIN_CONFIDENCE_INVALID,
        *SIZE_INVALID,
        *REMOVED_LIMIT,
        "gate-open-quote",
        "gate-trailing-backslash",
        "not-yaml",
        "not-utf8",
        "duplicate-key",
    ):
        cases.append((f"config {variant}", ["--plan", good, "--components", "docs", "--base", commits[variant]]))
    issue = sb.write_plan("unusable issue", issue_document())
    analysis = sb.write_plan("unusable analysis", analysis_document())
    plain = ["--plan", good, "--components", "docs", "--base", real]
    screen = sb.write_plan("unusable screen", screen_record())
    for flag, path in (("--issue-document", issue), ("--analysis", analysis), ("--screen", screen)):
        what = flag[2:]
        cases += [
            (f"{what} missing", plain + [flag, "cases/missing.md"]),
            (f"{what} unreadable", plain + [flag, "cases"]),
            (f"{what} not UTF-8", plain + [flag, not_utf8]),
            (f"{what} twice", plain + [flag, path, flag, path]),
            (f"{what} empty value", plain + [flag, ""]),
            (f"{what} without a value", plain + [flag]),
            (f"{what} value an argument name", plain + [flag, "--plan"]),
        ]
    for label, path, record in (
        ("analysis", analysis, None),
        ("plan", good, None),
        ("analysis", analysis, b'{"questions": []}\xff\n'),
        ("plan", good, b'{"questions": []}\xff\n'),
    ):
        target = sb.repo / path
        target = target.with_name(target.name[: -len(".md")] + ".result.json")
        if record is None:
            target.mkdir()
        else:
            write_record(sb.repo / path, record)
        args = plain + ["--analysis", analysis]
        proc, verdict = sb.floor(args)
        case = f"unusable {label} result record {'unreadable' if record is None else 'not UTF-8'}"
        T.check(
            f"{case}: exit 2, no verdict",
            proc.returncode == 2 and verdict is None and len(proc.stderr.strip().splitlines()) == 1,
            f"exit {proc.returncode}, verdict {'left' if verdict is not None else 'gone'}: {proc.stderr.strip()}",
        )
        why = "read failed" if record is None else "it is not UTF-8 at byte 17"
        T.check(
            f"{case}: the reason",
            proc.stderr.strip() == f"{FLOOR_PREFIX}cannot read the result record {target.relative_to(sb.repo)}: {why}",
            proc.stderr.strip(),
        )
        if record is None:
            target.rmdir()
        else:
            target.unlink()
    # The exact reasons, by case: the floor's own wording, the same in floor.py and in rules::plan_floor.
    gate = len(yq_json(CONFIG)["pipeline"]["gates"]["run"])  # the index of the gate the gate-* configs append
    messages = {
        "missing plan": "cannot read the plan cases/missing.md: no such file",
        "plan not UTF-8": f"cannot read the plan {not_utf8}: it is not UTF-8 at byte 8",
        "base without config": f"no {CONFIG_PATH} at {commits['noconfig']}",
        "unknown component": "--components 'nope' is not a component in the config",
        "empty component name": "--components has an empty name",
        "leading empty component name": "--components has an empty name",
        "repeated component name": "--components names 'docs' twice",
        "unknown second component": "--components 'nope' is not a component in the config",
        "config gate-open-quote": f"config: pipeline.gates.run[{gate}].command: does not split: a quote is not closed",
        "config gate-trailing-backslash": (
            f"config: pipeline.gates.run[{gate}].command: does not split: a backslash ends the command"
        ),
        "config not-yaml": f"config: {CONFIG_PATH} at the base is not valid YAML",
        "config not-utf8": f"config: {CONFIG_PATH} at the base is not UTF-8",
        "config duplicate-key": f"config: {CONFIG_PATH} at the base is not valid YAML",
    }
    if not RUST:
        # The Rust loader refuses the first old top-level key before it reaches pipeline (design #794 §10).
        messages["config old-shape"] = "config: pipeline.plan.approval is missing"
    for flag, what in (
        ("--issue-document", "issue document"),
        ("--analysis", "analysis"),
        ("--screen", "screen record"),
    ):
        messages[f"{flag[2:]} missing"] = f"cannot read the {what} cases/missing.md: no such file"
        messages[f"{flag[2:]} unreadable"] = f"cannot read the {what} cases: read failed"
        messages[f"{flag[2:]} not UTF-8"] = f"cannot read the {what} {not_utf8}: it is not UTF-8 at byte 8"
    for name, args in cases:
        proc, verdict = sb.floor(args)
        T.check(
            f"unusable {name}: exit 2, no verdict",
            proc.returncode == 2 and verdict is None and len(proc.stderr.strip().splitlines()) == 1,
            f"exit {proc.returncode}, verdict {'left' if verdict is not None else 'gone'}: {proc.stderr.strip()}",
        )
        if name in messages:
            T.check(
                f"unusable {name}: the reason",
                proc.stderr.strip() == f"{FLOOR_PREFIX}{messages[name]}",
                proc.stderr.strip(),
            )

    for old, new in (("always", "human"), ("never", "dangerously-auto")):
        proc, verdict = sb.floor(["--plan", good, "--components", "docs", "--base", commits[f"mode-{old}"]])
        T.check(
            f"unusable config mode-{old}: the reason names {new}",
            proc.stderr.strip().startswith(f"{FLOOR_PREFIX}config: pipeline.plan.approval.mode")
            and proc.stderr.strip().endswith(f"; {old} is now {new}"),
            proc.stderr.strip(),
        )

    if RUST:
        skip_under_rust("unusable yq missing", "runs_no_yq_and_no_python", "crates/runner/tests/plan_approval.rs")
        return
    bindir = sb.tmp / "git-only"
    bindir.mkdir()
    (bindir / "git").symlink_to(shutil.which("git"))
    env = dict(sb.env, PATH=str(bindir))
    proc, verdict = sb.floor(["--plan", good, "--components", "docs", "--base", real], env=env)
    T.check(
        "unusable yq missing: exit 2, no verdict",
        proc.returncode == 2 and verdict is None,
        f"exit {proc.returncode}: {proc.stderr.strip()}",
    )


def check_verdict_errors(sb: Sandbox, commits: dict) -> None:
    good = sb.write_plan("verdict errors good", plan_text())
    nofootprint = sb.write_plan(
        "verdict errors no footprint", plan_text(section="", opener="Nothing here.", block="", closer="\n")
    )
    args = [
        "--components",
        "docs",
        "--base",
        commits["real"],
        "--issue-document",
        sb.write_plan("verdict errors issue", issue_document()),
        "--analysis",
        sb.write_plan("verdict errors analysis", analysis_document()),
    ]
    for document in (good, args[-1]):
        write_record(sb.repo / document, result_record([]))
    verdict = sb.repo / VERDICT
    outputs = verdict.parent

    def exit_2(name: str, proc, line: str = None) -> None:
        lines = proc.stderr.strip().splitlines()
        ok = (
            proc.returncode == 2
            and len(lines) == 1
            and "Traceback" not in proc.stderr
            and (line is None or lines[0] == line)
        )
        T.check(name, ok, f"exit {proc.returncode}: {proc.stderr.strip()}")

    stale = f"{FLOOR_PREFIX}cannot delete the stale verdict {VERDICT}"

    outputs.mkdir(parents=True, exist_ok=True)
    verdict.unlink(missing_ok=True)
    verdict.mkdir()
    proc = sb.exec(["--plan", good, *args])
    exit_2("verdict a directory: exit 2, one-line error naming the stale verdict", proc, stale)
    T.check(
        "verdict a directory: no verdict written",
        verdict.is_dir() and not any(verdict.iterdir()) and not list(outputs.glob(".floor.*")),
    )
    verdict.rmdir()

    if os.geteuid() == 0:
        print("ok   verdict errors: read-only outputs skipped, running as root")
        return
    proc = sb.exec(["--plan", good, *args])
    T.check("read-only outputs: a clean verdict first", proc.returncode == 0 and verdict.is_file(), proc.stderr)
    outputs.chmod(0o555)
    try:
        proc = sb.exec(["--plan", nofootprint, *args])
        exit_2("read-only outputs, stale verdict: exit 2, one-line error naming the stale verdict", proc, stale)
    finally:
        outputs.chmod(0o755)
    verdict.unlink()
    outputs.chmod(0o555)
    try:
        proc = sb.exec(["--plan", good, *args])
        crash = None if RUST else "floor.py: internal error: unexpected PermissionError"
        exit_2("read-only outputs, no stale verdict: exit 2 from the catch-all", proc, crash)
        if RUST:
            skip_under_rust(
                "read-only outputs, no stale verdict: the internal error wording",
                "a_failed_write_is_one_line_exit_2",
                "crates/runner/tests/plan_approval.rs",
            )
        T.check(
            "read-only outputs, no stale verdict: no verdict written",
            not verdict.exists() and not list(outputs.glob(".floor.*")),
        )
    finally:
        outputs.chmod(0o755)


# --- decision -------------------------------------------------------------

RECORD_KEYS = [
    "tool",
    "version",
    "approval",
    "subject",
    "mode",
    "min_confidence",
    "layers",
    "judged_decision",
    "decision",
    "reasons",
]
FLOOR_LAYER_KEYS = ["status", "problems", "path", "sha256", "verdict", "rules", "not_evaluated"]
JUDGEMENT_LAYER_KEYS = [
    "status",
    "problems",
    "stage",
    "path",
    "sha256",
    "artifact",
    "harness",
    "model",
    "expected",
    "as_configured",
    "confidence",
    "band",
    "hard_triggers",
    "doubts",
    "reasons",
]
EXPECTED_JUDGE = {"harness": "claude", "model": "sonnet"}
REASON = "the change stays within the docs component"
ARTIFACT = "https://github.com/mintswarm/mintswarm/issues/34/artifacts/7"
SPAN_LIMIT = 600
SPAN_MARK = " … (truncated)"


# The assess stage's named bands: identifier -> (display name, lowest, highest confidence).
BANDS = {
    "blocked": ("Blocked", 0, 0),
    "uncertain": ("Uncertain", 1, 49),
    "needs-review": ("Needs review", 50, 79),
    "likely-safe": ("Likely safe", 80, 94),
    "safe": ("Safe", 95, 100),
}
HARD_TRIGGERS = [
    "criterion-not-met",
    "outside-scope",
    "not-revertible",
    "credentials",
    "weakens-safeguard",
    "undeclared-high",
]
AUTHORITY_TRIGGERS = ["not-revertible", "credentials", "weakens-safeguard", "undeclared-high"]
UNUSABLE_TRIGGERS = [t for t in HARD_TRIGGERS if t not in AUTHORITY_TRIGGERS]
DOUBT = {
    "statement": "the docs index may list the page twice",
    "consequence": "a duplicate entry in the index",
    "resolution": "check the index after the change",
}
# The mode and min_confidence of each base config Decider runs at, where they are not the config's name and 90.
CONFIG_MODES = {
    "real": EXPECTED_APPROVAL["mode"],
    "judged-95": "judged",
    "min-100": "judged",
    "judged-glossary": "judged",
    "judged-broken-glossary": "judged",
}
CONFIG_MIN_CONFIDENCE = {"judged-95": 95, "min-100": 100}


def envelope(band: str = "safe", confidence: int = None, triggers: list = None, doubts: list = None, reason=REASON):
    """An envelope object: a band at its lowest value, with a trigger for blocked and a doubt for likely-safe."""
    if confidence is None:
        confidence = BANDS[band][1]
    if triggers is None:
        triggers = ["criterion-not-met"] if band == "blocked" else []
    if doubts is None:
        doubts = [dict(DOUBT)] if band == "likely-safe" else []
    return {"confidence": confidence, "band": band, "hard_triggers": triggers, "reason": reason, "doubts": doubts}


SAFE = envelope("safe", 95)
NO_ENVELOPE = object()  # assessment_text: a frontmatter without `envelope`


def assessment_text(
    content=None,
    eol: str = "\n",
    title: str = "# Assessment: selftest case",
    extra: str = "",
    status: str = "complete",
    artefact: str = "assessment",
) -> str:
    """An assessment document with its envelope in the frontmatter: content is an envelope object, written as
    JSON, which is YAML, or the envelope's raw YAML text, or NO_ENVELOPE. The frontmatter's lines end with LF and
    the body's with `eol`."""
    content = SAFE if content is None else content
    reason = '""' if status == "complete" else '"an input is missing"'
    header = ["---", f"status: {status}", f"artefact: {artefact}", "questions: []", f"reason: {reason}"]
    if content is not NO_ENVELOPE:
        header.append("envelope: " + (content if isinstance(content, str) else json.dumps(content)))
    header.append("---")
    body = [title, "", "The judgement, in one line.", "", "## Reversibility", "", "A revert undoes it.", ""]
    return "\n".join(header) + "\n" + eol.join(body) + extra


def confidence_line(band: str, confidence: int, threshold: int = 90, reason: str = REASON, authority=()) -> str:
    requires = f" · requires the maintainer: {', '.join(f'`{t}`' for t in authority)}" if authority else ""
    return f"`{BANDS[band][0]} · {confidence}`{requires} (min_confidence {threshold}), `{reason}`"


SAFE_LINE = confidence_line("safe", 95)


def code_spans(text: str) -> list:
    return re.findall(r"`([^`\n]*)`", text)


def outside_spans(text: str) -> str:
    return re.sub(r"`[^`\n]*`", "", text)


# The glossary at the `judged-glossary` base commit, and the plan section that changes it.
BASE_GLOSSARY = (
    "# The vocabulary.\nterms:\n"
    '  - term: "bee"\n    definition: >-\n      Pushes.\n    kind: "project"\n\n'
    '  - term: "keeper"\n    aliases: ["merger"]\n    definition: >-\n      Merges.\n    kind: "project"\n'
    '    replaces: ["steward"]\n'
)
GLOSSARY_SECTION = (
    "\n## Glossary\n\n```yaml\nterms:\n"
    '  - { term: "decision", definition: "A standing choice @someone https://example.invalid/x", kind: "domain" }\n'
    '  - { term: "Keeper", definition: "Merges at the approved head.", kind: "domain", aliases: ["lander"],'
    ' see: ["bee"] }\n'
    'remove: ["BEE", "nobody"]\n```\n'
)
GLOSSARY_ROWS = [
    "Glossary changes this approval commits, against the glossary at the base commit:",
    "",
    "- **Adds:** `decision` (domain): `A standing choice @someone https://example.invalid/x`",
    "- **Changes:** `Keeper` (domain): `Merges at the approved head.`; was `Merges.`; kind was project; "
    "gains aliases `lander`; loses aliases `merger`; gains see `bee`; loses replaces `steward`",
    "- **Removes:** `BEE`: `Pushes.`",
    "- **Removes:** `nobody`: not in the glossary at the base commit",
]

# The plans Decider prepares: (plan text, issue document, analysis, floor.py's exit code).
HOSTILE_PACKAGE = "evil`pkg @someone https://example.invalid/x"
DECIDER_PLANS = {
    "clean": (plan_text(), issue_document(), analysis_document(), 0),
    "hit": (plan_text(footprint=base(files=["CLAUDE.md"])), issue_document(), analysis_document(), 1),
    "blocking": (plan_text(), issue_document(), analysis_document(), 1),
    "no footprint": (
        plan_text(section="", opener="Nothing here.", block="", closer="\n"),
        issue_document(),
        analysis_document(),
        1,
    ),
    "kind plan": (plan_text(), issue_document(kind="plan"), analysis_document(), 1),
    "two components": (
        plan_text(footprint=base(files=["docs/a.md", "web/index.html"])),
        issue_document(components="docs,web"),
        analysis_document(),
        0,
    ),
    "packages": (
        plan_text(footprint=base(new_dependencies=declared("good-pkg", "bad-pkg"))),
        issue_document(),
        analysis_document(),
        1,
    ),
    "screened": (
        plan_text(footprint=base(new_dependencies=declared("good-pkg"))),
        issue_document(),
        analysis_document(),
        0,
    ),
    "hostile package": (
        plan_text(footprint=base(new_dependencies=declared(HOSTILE_PACKAGE))),
        issue_document(),
        analysis_document(),
        0,
    ),
    "recorded": (
        plan_text(tail=plan_tail(questions="- **Assumption:** Is the order free? → Yes.\n")),
        issue_document(),
        analysis_document("- **Must decide:** Which component owns it?\n"),
        1,
    ),
    "assumed": (
        plan_text(tail=plan_tail(questions="- **Assumption:** Is the order free? → Yes.\n")),
        issue_document(),
        analysis_document("- **Non-blocking (assumed):** Is the name free? → Yes.\n"),
        0,
    ),
    "related": (
        frontmatter(
            "plan",
            [("must_decide", "Is #12 the same change?"), ("must_decide", "Does #13 still stand?")],
            [("#12", "duplicate"), ("#13", "contradicts")],
        )
        + plan_text(),
        issue_document(),
        analysis_document(),
        1,
    ),
    "glossary": (plan_text(after=GLOSSARY_SECTION), issue_document(), analysis_document(), 0),
    "glossary none": (plan_text(after="\n## Glossary\n\nNone.\n"), issue_document(), analysis_document(), 0),
    "glossary unusable": (plan_text(after="\n## Glossary\n\nSome prose.\n"), issue_document(), analysis_document(), 0),
}
# The --components value Decider gives floor.py, and decision.py by default, for a plan; "docs" when not listed.
DECIDER_COMPONENTS = {"two components": "docs,web"}
# The result records Decider writes beside the analysis and the plan: (analysis's, plan's); records
# without questions when not listed.
DECIDER_RECORDS = {
    "blocking": (result_record([("must_decide", "Which component owns it?")]), result_record([])),
    "recorded": (
        result_record([("must_decide", "Which component owns it?")]),
        result_record([("assumption", "Is the order free?")]),
    ),
    "assumed": (
        result_record([("assumption", "Is the name free?")]),
        result_record([("assumption", "Is the order free?")]),
    ),
    "related": (
        result_record([]),
        result_record([("must_decide", "Is #12 the same change?"), ("must_decide", "Does #13 still stand?")]),
    ),
}
# The screen records Decider gives floor.py, and decision.py by default, for a plan.
DECIDER_SCREENS = {
    "packages": screen_record(
        [
            screened_package("good-pkg"),
            screened_package(
                "bad-pkg",
                version="0.9.0",
                disqualifiers=["advisory", "typosquat"],
                problems={
                    "advisories": [{"id": "GHSA-0000-1111-2222", "summary": "bad", "source": "osv", "aliases": []}],
                    "yanked": False,
                    "deprecated": None,
                    "typosquat_of": "good-pkg",
                },
            ),
        ]
    ),
    "screened": screen_record([screened_package("good-pkg")]),
    "hostile package": screen_record([screened_package(HOSTILE_PACKAGE, version="1.0 @someone")]),
}


class Decider:
    """Runs decision.py in the sandbox after a real floor.py run at the same base commit and documents."""

    def __init__(self, sb: Sandbox, commits: dict):
        self.sb = sb
        self.commits = commits
        self.prepared = {}

    def floor_verdict(
        self, ctx: dict, issue: str = None, analysis: str = None, documents: bool = True, screen="ctx"
    ) -> bytes:
        """floor.py's verdict for ctx's plan, with ctx's documents, other ones, or none; screen: "ctx" (ctx's
        screen record, if any), None (none) or a path."""
        args = ["--plan", ctx["plan"], "--components", ctx["components"], "--base", ctx["commit"]]
        if documents:
            args += ["--issue-document", issue or ctx["issue"], "--analysis", analysis or ctx["analysis"]]
        screen = ctx["screen"] if screen == "ctx" else screen
        if screen is not None:
            args += ["--screen", screen]
        proc = self.sb.exec(args)
        if proc.returncode not in (0, 1):
            raise RuntimeError(f"selftest bug: floor.py exit {proc.returncode}: {proc.stderr.strip()}")
        return (self.sb.repo / VERDICT).read_bytes()

    def prepare(self, config: str, plan: str) -> dict:
        key = (config, plan)
        if key not in self.prepared:
            text, issue, analysis, code = DECIDER_PLANS[plan]
            ctx = {
                "plan": self.sb.write_plan(f"decision {config} {plan}", text),
                "issue": self.sb.write_plan(f"decision {config} {plan} issue", issue),
                "analysis": self.sb.write_plan(f"decision {config} {plan} analysis", analysis),
                "commit": self.commits[config],
                "components": DECIDER_COMPONENTS.get(plan, "docs"),
                "screen": None,
            }
            if plan in DECIDER_SCREENS:
                ctx["screen"] = self.sb.write_plan(f"decision {config} {plan} screen", DECIDER_SCREENS[plan])
            records = DECIDER_RECORDS.get(plan, (result_record([]), result_record([])))
            for document, record in zip(("analysis", "plan"), records):
                ctx[f"{document}_record"] = write_record(self.sb.repo / ctx[document], record)
            proc = self.sb.exec(
                [
                    "--plan",
                    ctx["plan"],
                    "--components",
                    ctx["components"],
                    "--base",
                    ctx["commit"],
                    "--issue-document",
                    ctx["issue"],
                    "--analysis",
                    ctx["analysis"],
                    *(["--screen", ctx["screen"]] if ctx["screen"] is not None else []),
                ]
            )
            if proc.returncode != code:
                raise RuntimeError(f"selftest bug: floor.py exit {proc.returncode} for {key}: {proc.stderr.strip()}")
            ctx["verdict"] = (self.sb.repo / VERDICT).read_bytes()
            self.prepared[key] = ctx
        return self.prepared[key]

    def run(
        self,
        name: str,
        config: str = "judged",
        plan: str = "clean",
        verdict="floor",
        assessment=SAFE,
        harness: str = "claude",
        model: str = "sonnet",
        artifact: str = ARTIFACT,
        screen="ctx",
        components: str = None,
    ):
        """verdict: "floor" (the real one), None (missing), a function editing the JSON, or bytes; screen:
        "ctx" (the plan's screen record, if any), None (no --screen) or a path; components: the --components
        value, the one the plan's floor ran with when None."""
        return self.decide(name, config, plan, verdict, assessment, harness, model, artifact, screen, components)

    def run_floor_only(self, name: str, config: str = "dangerously-auto", plan: str = "clean", verdict="floor"):
        """decision.py without the assessment arguments, as under dangerously-auto, with its record checked.

        Not through run(), whose every call plan_decision_capture.py records with the assessment arguments."""
        return self.decide(name, config, plan, verdict, NO_ASSESSMENT, None, None, None, "ctx", None)

    def run_unusable(self, name: str, config: str, plan: str = "clean", extra: list = ()):
        """decision.py at config, with ctx's documents and the extra arguments, which must exit 2 with no record."""
        ctx = self.prepare("judged", plan)
        args = [
            "--issue",
            "34",
            "--components",
            ctx["components"],
            "--plan",
            ctx["plan"],
            "--issue-document",
            ctx["issue"],
            "--analysis",
            ctx["analysis"],
            "--base",
            self.commits[config],
            *extra,
        ]
        record = self.sb.repo / RECORD
        record.write_text('{"stale": true}\n', encoding="utf-8")
        proc = self.sb.exec(args, script=DECISION)
        T.check(
            f"{name}: exit 2, no record, empty stdout, one stderr line",
            proc.returncode == 2
            and not record.exists()
            and proc.stdout == ""
            and len(proc.stderr.strip().splitlines()) == 1,
            f"exit {proc.returncode}, record {'left' if record.exists() else 'gone'}: {proc.stderr.strip()}",
        )
        return proc

    def decide(self, name, config, plan, verdict, assessment, harness, model, artifact, screen, components):
        """run() and run_floor_only(): assessment NO_ASSESSMENT gives no assessment arguments."""
        ctx = self.prepare(config, plan)
        path = self.sb.repo / VERDICT
        path.unlink(missing_ok=True)
        if verdict == "floor":
            path.write_bytes(ctx["verdict"])
        elif callable(verdict):
            document = json.loads(ctx["verdict"])
            verdict(document)
            path.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
        elif verdict is not None:
            path.write_bytes(verdict)
        expected = assessment if isinstance(assessment, dict) else None
        if assessment is NO_ASSESSMENT:
            rel = None
        elif assessment is None:
            rel = "cases/no-such-assessment.md"
        else:
            content = assessment_text(assessment) if expected is not None else assessment
            rel = self.sb.write_plan(f"assessment {name}", content)
        args = [
            "--issue",
            "34",
            "--components",
            components or ctx["components"],
            "--plan",
            ctx["plan"],
            "--issue-document",
            ctx["issue"],
            "--analysis",
            ctx["analysis"],
            "--base",
            ctx["commit"],
        ]
        if rel is not None:
            args += ["--assessment", rel, "--assessment-artifact", artifact, "--harness", harness, "--model", model]
        screen = ctx["screen"] if screen == "ctx" else screen
        if screen is not None:
            args += ["--screen", screen]
        record_path = self.sb.repo / RECORD
        record_path.write_text('{"stale": true}\n', encoding="utf-8")
        proc = self.sb.exec(args, script=DECISION)
        record = None
        if record_path.exists():
            try:
                record = json.loads(record_path.read_text(encoding="utf-8"))
            except ValueError:
                record = "unparsable"
        expect = {
            "ctx": ctx,
            "components": components or ctx["components"],
            "config": config,
            "assessment": rel,
            "artifact": artifact,
            "harness": harness,
            "model": model,
            "envelope": expected,
        }
        check_record(name, proc, record, expect, self.sb.repo)
        return proc, record


def check_record(name: str, proc, record, expect: dict, repo: Path) -> bool:
    if not isinstance(record, dict):
        return T.check(f"{name}: record shape", False, f"no record (exit {proc.returncode}): {proc.stderr.strip()}")
    problems = []
    ctx = expect["ctx"]
    mode = CONFIG_MODES.get(expect["config"], expect["config"])
    threshold = CONFIG_MIN_CONFIDENCE.get(expect["config"], 90)
    if list(record) != RECORD_KEYS:
        return T.check(f"{name}: record shape", False, f"keys {list(record)}")
    if (record["tool"], record["version"], record["approval"]) != ("mintswarm-approval-decision", 4, "plan"):
        problems.append("tool, version or approval")
    plan_sha = hashlib.sha256((repo / ctx["plan"]).read_bytes()).hexdigest()
    subject = {
        "issue": 34,
        "components": expect["components"].split(","),
        "plan": {"path": ctx["plan"], "sha256": plan_sha},
        "base": {"ref": ctx["commit"], "commit": ctx["commit"]},
    }
    if record["subject"] != subject:
        problems.append(f"subject {record['subject']}")
    if record["mode"] != mode:
        problems.append(f"mode {record['mode']!r}, expected {mode!r}")
    if type(record["min_confidence"]) is not int or record["min_confidence"] != threshold:
        problems.append(f"min_confidence {record['min_confidence']!r}, expected {threshold}")
    layers = record["layers"]
    if not isinstance(layers, dict) or list(layers) != ["floor", "judgement"]:
        return T.check(f"{name}: record shape", False, f"layers {layers!r}")
    fl, jd = layers["floor"], layers["judgement"]
    if list(fl) != FLOOR_LAYER_KEYS:
        return T.check(f"{name}: record shape", False, f"floor layer keys {list(fl)}")
    if list(jd) != JUDGEMENT_LAYER_KEYS:
        return T.check(f"{name}: record shape", False, f"judgement layer keys {list(jd)}")
    not_run = jd["status"] == "not-run"
    if not_run != (mode == "dangerously-auto"):
        problems.append(f"judgement status {jd['status']!r} under mode {mode!r}")
    for label, layer in (("floor", fl), ("judgement", jd)):
        if layer["status"] not in ("usable", "unusable") and not (label == "judgement" and not_run):
            problems.append(f"{label} status {layer['status']!r}")
        if not isinstance(layer["problems"], list) or not all(isinstance(x, str) for x in layer["problems"]):
            problems.append(f"{label} problems not strings")
        elif (layer["status"] != "unusable") == bool(layer["problems"]):
            problems.append(f"{label} {layer['status']} with {len(layer['problems'])} problems")

    verdict_path = repo / VERDICT
    verdict_bytes = verdict_path.read_bytes() if verdict_path.exists() else None
    if fl["path"] != str(VERDICT):
        problems.append("floor path")
    if fl["sha256"] != (hashlib.sha256(verdict_bytes).hexdigest() if verdict_bytes is not None else None):
        problems.append("floor sha256")
    if fl["status"] == "usable":
        verdict = json.loads(verdict_bytes)
        if (fl["verdict"], fl["rules"], fl["not_evaluated"]) != (
            verdict["verdict"],
            verdict["rules"],
            verdict["not_evaluated"],
        ):
            problems.append("floor layer differs from the verdict")
        if len(fl["rules"]) + len(fl["not_evaluated"]) != len(RULES) or not all(
            list(r) == ["rule", "result", "reasons"] for r in fl["rules"]
        ):
            problems.append(f"floor layer rules and not_evaluated are not the {len(RULES)} rules")
    elif (fl["verdict"], fl["rules"], fl["not_evaluated"]) != (None, [], []):
        problems.append("unusable floor layer holds content")

    if expect["assessment"] is None:
        # No assessment arguments: the not-run layer of dangerously-auto.
        as_configured = False
        fixed = {
            "stage": "assess",
            "path": "",
            "sha256": None,
            "artifact": "",
            "harness": "",
            "model": "",
            "expected": EXPECTED_JUDGE,
            "as_configured": False,
        }
    else:
        assessment = repo / expect["assessment"]
        assessment_sha = hashlib.sha256(assessment.read_bytes()).hexdigest() if assessment.exists() else None
        as_configured = {"harness": expect["harness"], "model": expect["model"]} == EXPECTED_JUDGE
        fixed = {
            "stage": "assess",
            "path": expect["assessment"],
            "sha256": assessment_sha,
            "artifact": expect["artifact"],
            "harness": expect["harness"],
            "model": expect["model"],
            "expected": EXPECTED_JUDGE,
            "as_configured": as_configured,
        }
    wrong = [k for k, v in fixed.items() if jd[k] != v]
    if wrong:
        problems.append(f"judgement {', '.join(wrong)}")
    usable = jd["status"] == "usable"
    fields = (jd["confidence"], jd["band"], jd["hard_triggers"], jd["doubts"], jd["reasons"])
    if usable:
        band = BANDS.get(jd["band"]) if isinstance(jd["band"], str) else None
        if (
            band is None
            or type(jd["confidence"]) is not int
            or not band[1] <= jd["confidence"] <= band[2]
            or not all(t in HARD_TRIGGERS for t in jd["hard_triggers"])
            or any(t not in AUTHORITY_TRIGGERS for t in jd["hard_triggers"]) != (jd["band"] == "blocked")
            or len(jd["reasons"]) != 1
        ):
            problems.append(f"judgement {fields!r}")
        want = expect["envelope"]
        if want is not None and fields != (
            want["confidence"],
            want["band"],
            want["hard_triggers"],
            want["doubts"],
            [want["reason"]],
        ):
            problems.append(f"judgement {fields!r} differs from the envelope")
    elif fields != (None, None, [], [], []):
        problems.append(f"{jd['status']} judgement layer holds content")

    clean = fl["status"] == "usable" and fl["verdict"] == "clean"
    confident = usable and not jd["hard_triggers"] and jd["confidence"] >= threshold
    judged = "auto" if clean and (not_run or (confident and as_configured)) else "human"
    decision = {"shadow": "human", "judged": judged, "dangerously-auto": judged}.get(mode)
    if record["judged_decision"] != judged:
        problems.append(f"judged_decision {record['judged_decision']!r}, expected {judged!r}")
    if record["decision"] != decision:
        problems.append(f"decision {record['decision']!r}, expected {decision!r}")
    if proc.returncode != (0 if record["decision"] == "auto" else 1):
        problems.append(f"exit {proc.returncode} with decision {record['decision']!r}")
    reasons = record["reasons"]
    if (
        not isinstance(reasons, list)
        or not all(isinstance(x, str) for x in reasons)
        or not reasons
        or not reasons[0].startswith(f"mode {mode}:")
    ):
        problems.append(f"reasons {reasons!r}")
    elif usable:
        triggers = jd["hard_triggers"]
        wanted = [f"judgement: confidence {jd['confidence']} (band {jd['band']})"]
        unusable = [t for t in triggers if t not in AUTHORITY_TRIGGERS]
        authority = [t for t in triggers if t in AUTHORITY_TRIGGERS]
        if unusable:
            wanted.append(f"judgement: hard trigger {', '.join(unusable)}")
        if authority:
            wanted.append(f"judgement: requires the maintainer: {', '.join(authority)}")
        if not triggers and jd["confidence"] < threshold:
            wanted.append(f"judgement: confidence below min_confidence {threshold}")
        listed = [x for x in reasons if x.startswith("judgement: ") and "as configured" not in x]
        if listed != wanted:
            problems.append(f"judgement reasons {listed!r}, expected {wanted!r}")
    elif not_run:
        listed = [x for x in reasons if x.startswith("judgement: ")]
        if listed != ["judgement: not run"]:
            problems.append(f"judgement reasons {listed!r}, expected ['judgement: not run']")
    if record["decision"] == "human" and mode == "shadow":
        if not proc.stdout.startswith("### Shadow record: plan approval\n"):
            problems.append("no shadow-record comment in shadow mode")
    elif record["decision"] == "human" and proc.stdout != "":
        problems.append("stdout not empty for human")
    if record["decision"] == "auto" and "approved without a human" not in proc.stdout:
        problems.append("no comment for auto")
    warnings = [f"warning: {mode_warning('pipeline.plan.approval.mode')}"] if not_run else []
    lines = proc.stderr.strip().splitlines()
    if len(lines) != len(warnings) + 1 or lines[:-1] != warnings:
        problems.append(f"stderr {proc.stderr!r}")
    elif not lines[-1].startswith(f"decision: {record['decision']} (mode {mode}, "):
        problems.append(f"the decision line {lines[-1]!r}")
    elif not_run and "judgement not run" not in lines[-1]:
        problems.append(f"the decision line {lines[-1]!r} does not say the judgement did not run")
    return T.check(f"{name}: record shape", not problems, "; ".join(problems))


def expect_decision(
    name: str, result, decision: str, judged: str = None, floor_status: str = None, judgement_status: str = None
) -> dict:
    proc, record = result
    if not isinstance(record, dict) or not isinstance(record.get("layers"), dict):
        T.check(f"{name}: decision {decision}", False, f"no record (exit {proc.returncode})")
        return {}
    got = {"decision": record["decision"]}
    want = {"decision": decision}
    if judged is not None:
        got["judged"], want["judged"] = record["judged_decision"], judged
    if floor_status is not None:
        got["floor"], want["floor"] = record["layers"]["floor"]["status"], floor_status
    if judgement_status is not None:
        got["judgement"], want["judgement"] = record["layers"]["judgement"]["status"], judgement_status
    T.check(
        f"{name}: decision {decision}" + "".join(f", {k} {v}" for k, v in want.items() if k != "decision"),
        got == want and proc.returncode == (0 if decision == "auto" else 1),
        f"got {got}, exit {proc.returncode}",
    )
    return record


def check_comment(name: str, proc, floor_line: str, confidence: str, triggers: str = "none") -> None:
    out = proc.stdout
    lines = out.splitlines()
    ok = (
        bool(lines)
        and lines[0] == "### Plan approved without a human"
        and f"- **Floor:** {floor_line}" in lines
        and f"- **Confidence:** {confidence}" in lines
        and (triggers is None or f"- **Hard triggers:** {triggers}" in lines)
        and any(
            line.startswith("**To veto:**") and "awaiting plan approval" in line and "rejection at PR approval" in line
            for line in lines
        )
        and "PR approval stays with a human in every mode." in lines
    )
    T.check(f"{name}: comment has the heading, floor, confidence, hard triggers and veto", ok, repr(out))


def check_shadow_comment(name: str, proc, floor_start: str, confidence: str, judged: str) -> None:
    lines = proc.stdout.splitlines()
    floor = next((line for line in lines if line.startswith("- **Floor:** ")), "")
    ok = (
        bool(lines)
        and lines[0] == "### Shadow record: plan approval"
        and any(line.startswith("- **Plan:** ") and "footprint: " in line for line in lines)
        and any(
            line.startswith("- **Assess:** stage `assess`, `claude` with `sonnet`, as configured") for line in lines
        )
        and f"- **Confidence:** {confidence}" in lines
        and "- **Hard triggers:** none" in lines
        and floor_start in floor
        and "clean: `" in floor
        and f"- **Would-be decision:** `{judged}` (`judged_decision`)" in lines
        and "- **Decision:** `human`" in lines
        and "- **Maintainer decision:** pending" in lines
    )
    T.check(f"{name}: shadow-record comment has the heading and rows", ok, repr(proc.stdout))


def check_decision_bands(d: Decider) -> None:
    proc, record = d.run("judged clean safe 95")
    expect_decision("judged clean safe 95", (proc, record), "auto", "auto", "usable", "usable")
    check_comment("judged clean safe 95", proc, f"clean, {len(RULES)} of {len(RULES)} rules", SAFE_LINE)
    expect_decision(
        "judged hit safe 100",
        d.run("judged hit safe 100", plan="hit", assessment=envelope("safe", 100)),
        "human",
        "human",
        "usable",
        "usable",
    )
    for trigger in UNUSABLE_TRIGGERS:
        name = f"judged blocked 0 {trigger}"
        proc, record = d.run(name, assessment=envelope("blocked", 0, [trigger]))
        expect_decision(name, (proc, record), "human", "human", "usable", "usable")
    for triggers in [[t] for t in AUTHORITY_TRIGGERS] + [AUTHORITY_TRIGGERS]:
        name = f"judged safe 100 {' '.join(triggers)}"
        proc, record = d.run(name, assessment=envelope("safe", 100, triggers))
        expect_decision(name, (proc, record), "human", "human", "usable", "usable")
        want = f"judgement: requires the maintainer: {', '.join(triggers)}"
        T.check(f"{name}: reason {want!r}", want in record.get("reasons", []), repr(record.get("reasons")))
    name = "judged needs-review 62 weakens-safeguard"
    expect_decision(
        name,
        d.run(name, assessment=envelope("needs-review", 62, ["weakens-safeguard"])),
        "human",
        "human",
        "usable",
        "usable",
    )
    for trigger in UNUSABLE_TRIGGERS:
        for band, confidence in (("safe", 100), ("needs-review", 60)):
            name = f"judged {band} {confidence} unusable {trigger}"
            expect_decision(
                name,
                d.run(name, assessment=envelope(band, confidence, [trigger])),
                "human",
                "human",
                "usable",
                "unusable",
            )
    name = "judged blocked 0 only credentials"
    expect_decision(
        name, d.run(name, assessment=envelope("blocked", 0, ["credentials"])), "human", "human", "usable", "unusable"
    )
    name = "judged blocked 0 criterion-not-met credentials"
    expect_decision(
        name,
        d.run(name, assessment=envelope("blocked", 0, ["criterion-not-met", "credentials"])),
        "human",
        "human",
        "usable",
        "usable",
    )
    proc, record = d.run(
        "shadow blocked two triggers",
        config="real",
        assessment=envelope("blocked", 0, ["criterion-not-met", "credentials"]),
    )
    expect_decision("shadow blocked two triggers", (proc, record), "human", "human", "usable", "usable")
    lines = proc.stdout.splitlines()
    T.check(
        "shadow blocked two triggers: the authority trigger in the Confidence row, the unusable one in Hard triggers",
        bool(lines)
        and lines[0] == "### Shadow record: plan approval"
        and f"- **Confidence:** {confidence_line('blocked', 0, authority=['credentials'])}" in lines
        and "- **Hard triggers:** `criterion-not-met`" in lines,
        repr(proc.stdout),
    )
    edges = [
        ("uncertain", 1, "human"),
        ("uncertain", 49, "human"),
        ("needs-review", 50, "human"),
        ("needs-review", 79, "human"),
        ("likely-safe", 80, "human"),
        ("likely-safe", 89, "human"),
        ("likely-safe", 90, "auto"),
        ("likely-safe", 94, "auto"),
        ("safe", 95, "auto"),
        ("safe", 100, "auto"),
    ]
    for band, confidence, want in edges:
        name = f"judged {band} {confidence}"
        expect_decision(name, d.run(name, assessment=envelope(band, confidence)), want, want, "usable", "usable")
    for config, confidence, want in (
        ("judged-95", 94, "human"),
        ("judged-95", 95, "auto"),
        ("min-100", 99, "human"),
        ("min-100", 100, "auto"),
    ):
        band = "safe" if confidence >= 95 else "likely-safe"
        name = f"{config} {band} {confidence}"
        proc, record = d.run(name, config=config, assessment=envelope(band, confidence))
        expect_decision(name, (proc, record), want, want, "usable", "usable")
        if want == "auto":
            check_comment(
                name,
                proc,
                f"clean, {len(RULES)} of {len(RULES)} rules",
                confidence_line(band, confidence, CONFIG_MIN_CONFIDENCE[config]),
            )

    doubts = [DOUBT, {"statement": "a second doubt", "consequence": "a stale link", "resolution": "run the checker"}]
    proc, record = d.run("judged likely-safe two doubts", assessment=envelope("likely-safe", 92, doubts=doubts))
    expect_decision("judged likely-safe two doubts", (proc, record), "auto", "auto", "usable", "usable")
    rows = [line for line in proc.stdout.splitlines() if line.startswith("- **Doubt:** ")]
    T.check(
        "judged likely-safe two doubts: one Doubt row per doubt, in order",
        rows
        == [
            f"- **Doubt:** `{x['statement']}`; if wrong: `{x['consequence']}`; resolved by: `{x['resolution']}`"
            for x in doubts
        ]
        and f"- **Confidence:** {confidence_line('likely-safe', 92)}" in proc.stdout.splitlines(),
        repr(proc.stdout),
    )


def malformed_assessments() -> list:
    """(label, content, problem): each makes the judgement unusable with that one problem."""

    def keyed(change) -> dict:
        document = dict(SAFE)
        change(document)
        return document

    def doubt_without(key: str) -> dict:
        return {k: v for k, v in DOUBT.items() if k != key}

    raw = json.dumps(SAFE, indent=2)
    fence_only = f"# Assessment\n\n95 confidence: {REASON}\n\n```json\n{raw}\n```\n"
    not_usable = "the assessment's frontmatter is not usable"
    in_band = "the assessment's band must be blocked exactly when hard_triggers lists an unusable trigger"
    return [
        ("missing assessment", None, "the assessment is missing"),
        ("assessment not UTF-8", assessment_text().encode("utf-8") + b"\xff\n", "the assessment is not UTF-8"),
        ("no frontmatter", "# Assessment: selftest case\n\nThe judgement.\n", not_usable),
        ("a fence-only document", fence_only, not_usable),
        ("a complete reply without an envelope", assessment_text(NO_ENVELOPE), not_usable),
        ("envelope a list", assessment_text("[" + json.dumps(SAFE) + "]"), not_usable),
        ("envelope a scalar", assessment_text("95"), not_usable),
        ("unknown band", assessment_text(envelope("risky", 95)), not_usable),
        ("band as a range", assessment_text(envelope("80-94", 92, doubts=[DOUBT])), not_usable),
        ("band as its display name", assessment_text(envelope("Likely safe", 92, doubts=[DOUBT])), not_usable),
        ("confidence a string", assessment_text(envelope("safe", "95")), not_usable),
        ("confidence a float", assessment_text(envelope("safe", 95.5)), not_usable),
        ("confidence true", assessment_text(envelope("blocked", True)), not_usable),
        ("confidence -1", assessment_text(envelope("blocked", -1)), not_usable),
        ("reason not a string", assessment_text(envelope(reason=["a reason"])), not_usable),
        ("hard_triggers not a list", assessment_text(envelope("blocked", 0, {"a": "credentials"})), not_usable),
        (
            "a doubt missing a field",
            assessment_text(envelope("likely-safe", 92, doubts=[doubt_without("resolution")])),
            not_usable,
        ),
        ("extra key", assessment_text(keyed(lambda e: e.update(samples=1))), not_usable),
        ("missing confidence", assessment_text(keyed(lambda e: e.pop("confidence"))), not_usable),
        (
            "a line break in the reason",
            assessment_text(envelope(reason="one\ntwo")),
            not_usable,
        ),
        (
            "a failed reply without an envelope",
            assessment_text(NO_ENVELOPE, status="failed"),
            "the assessment has no envelope",
        ),
        (
            "a landing document",
            assessment_text(artefact="landing"),
            "the assessment's artefact is not assessment",
        ),
        ("a Risk: line", assessment_text(extra="Risk: low\n"), "the assessment has a line starting with 'Risk:'"),
        (
            "no title",
            assessment_text(title="Assessment: selftest case"),
            "the assessment does not start with a '# ' title",
        ),
        (
            "confidence 101",
            assessment_text(envelope("safe", 101)),
            "the assessment's confidence is not an integer from 0 to 100",
        ),
        (
            "safe at 90",
            assessment_text(envelope("safe", 90)),
            "the assessment's confidence is outside its band's range",
        ),
        (
            "likely-safe at 95",
            assessment_text(envelope("likely-safe", 95)),
            "the assessment's confidence is outside its band's range",
        ),
        (
            "blocked at 1",
            assessment_text(envelope("blocked", 1)),
            "the assessment's confidence is outside its band's range",
        ),
        (
            "an unknown trigger",
            assessment_text(envelope("blocked", 0, ["risky"])),
            "the assessment's hard_triggers lists an unknown hard trigger identifier",
        ),
        (
            "a repeated trigger",
            assessment_text(envelope("blocked", 0, ["credentials", "credentials"])),
            "the assessment's hard_triggers repeats a trigger",
        ),
        ("blocked without a trigger", assessment_text(envelope("blocked", 0, [])), in_band),
        (
            "an unusable trigger outside blocked",
            assessment_text(envelope("needs-review", 60, ["criterion-not-met"])),
            in_band,
        ),
        ("empty reason", assessment_text(envelope(reason="")), "the assessment's envelope gives no reason"),
        (
            "reason of format characters",
            assessment_text(envelope(reason="\u200b\u2060 ")),
            "the assessment's envelope gives no reason",
        ),
        (
            "11 doubts",
            assessment_text(envelope("likely-safe", 92, doubts=[DOUBT] * 11)),
            "the assessment has more than 10 doubts",
        ),
        (
            "a doubt with an empty field",
            assessment_text(envelope("likely-safe", 92, doubts=[dict(DOUBT, statement="")])),
            "a doubt has an empty statement, consequence or resolution",
        ),
        (
            "a doubt field of format characters",
            assessment_text(envelope("likely-safe", 92, doubts=[dict(DOUBT, resolution="\u200b")])),
            "a doubt has an empty statement, consequence or resolution",
        ),
        (
            "safe with a doubt",
            assessment_text(envelope("safe", 95, doubts=[DOUBT])),
            "the assessment's band is safe with a doubt",
        ),
        (
            "likely-safe without a doubt",
            assessment_text(envelope("likely-safe", 92, doubts=[])),
            "the assessment's band is likely-safe without a doubt",
        ),
    ]


def check_decision_judged(d: Decider) -> None:
    check_decision_bands(d)
    expect_decision("judged no verdict", d.run("judged no verdict", verdict=None), "human", "human", "unusable")
    expect_decision(
        "judged unparsable verdict",
        d.run("judged unparsable verdict", verdict=b"{ not json\n"),
        "human",
        "human",
        "unusable",
    )
    duplicate = d.prepare("judged", "clean")["verdict"].replace(
        b'"mode": "judged",', b'"mode": "judged",\n  "mode": "judged",', 1
    )
    expect_decision(
        "judged duplicate key", d.run("judged duplicate key", verdict=duplicate), "human", "human", "unusable"
    )

    def setter(*path, value):
        def edit(document):
            target = document
            for key in path[:-1]:
                target = target[key]
            target[path[-1]] = value

        return edit

    def missing_rule(document):
        document["rules"].pop()

    def hit_in_clean(document):
        document["rules"][1] = {"rule": RULES[1], "result": "hit", "reasons": ["edited"]}

    def skipped(document):
        document["not_evaluated"] = [document["rules"].pop()["rule"]]

    def reordered(document):
        mode = document.pop("mode")
        document["mode"] = mode

    edits = [
        ("plan sha256", setter("plan", "sha256", value="0" * 64)),
        ("base commit", setter("base", "commit", value=d.commits["human"])),
        ("components", setter("components", value=["web"])),
        ("components a string", setter("components", value="docs")),
        ("mode", setter("mode", value="dangerously-auto")),
        ("tool", setter("tool", value="another-floor")),
        ("version 1", setter("version", value=1)),
        ("issue_document sha256", setter("issue_document", "sha256", value="0" * 64)),
        ("analysis sha256", setter("analysis", "sha256", value="0" * 64)),
        ("issue_document null", setter("issue_document", value=None)),
        ("version true", setter("version", value=True)),
        ("a missing rule", missing_rule),
        ("clean verdict with a hit rule", hit_in_clean),
        ("non-empty not_evaluated", skipped),
        ("keys out of order", reordered),
    ]
    for label, edit in edits:
        expect_decision(
            f"judged verdict {label}",
            d.run(f"judged verdict {label}", verdict=edit),
            "human",
            "human",
            "unusable",
            "usable",
        )

    for label, content, problem in malformed_assessments():
        proc, record = d.run(f"judged {label}", assessment=content)
        expect_decision(f"judged {label}", (proc, record), "human", "human", "usable", "unusable")
        T.check(
            f"judged {label}: the problem",
            isinstance(record, dict) and record["layers"]["judgement"]["problems"] == [problem],
            str(record and record.get("layers", {}).get("judgement", {}).get("problems")),
        )

    for label, content in (
        ("trailing space", assessment_text(eol=" \t\n")),
        ("CRLF", assessment_text(eol="\r\n")),
        (
            "no hard_triggers or doubts",
            assessment_text('{"confidence": 95, "band": "safe", "reason": "' + REASON + '"}'),
        ),
        (
            "null hard_triggers and doubts",
            assessment_text(
                "\n  confidence: 95\n  band: safe\n  hard_triggers: null\n  doubts:\n  reason: " + json.dumps(REASON)
            ),
        ),
    ):
        proc, record = d.run(f"judged {label}", assessment=content)
        expect_decision(f"judged {label}", (proc, record), "auto", "auto", "usable", "usable")
        T.check(
            f"judged {label}: safe 95 with the reason",
            isinstance(record, dict)
            and record["layers"]["judgement"]["reasons"] == [REASON]
            and record["layers"]["judgement"]["confidence"] == 95,
        )

    for label, harness, model in (("other model", "claude", "opus"), ("other harness", "codex", "sonnet")):
        proc, record = d.run(f"judged {label}", harness=harness, model=model)
        expect_decision(f"judged {label}", (proc, record), "human", "human", "usable", "usable")
        T.check(
            f"judged {label}: as_configured false, with a reason",
            isinstance(record, dict)
            and record["layers"]["judgement"]["as_configured"] is False
            and "judgement: harness or model not as configured" in record["reasons"],
        )

    expect_decision(
        "judged two components",
        d.run("judged two components", plan="two components"),
        "auto",
        "auto",
        "usable",
        "usable",
    )
    for label, components in (("reordered", "web,docs"), ("different", "docs")):
        proc, record = d.run(f"judged components {label}", plan="two components", components=components)
        expect_decision(f"judged components {label}", (proc, record), "human", "human", "unusable", "usable")
        T.check(
            f"judged components {label}: the binding problem",
            isinstance(record, dict)
            and record["layers"]["floor"]["problems"] == ["the floor verdict's components do not match --components"],
            str(record and record.get("layers", {}).get("floor", {}).get("problems")),
        )

    clean_verdict = json.loads(d.prepare("judged", "clean")["verdict"])
    hit_verdict = json.loads(d.prepare("judged", "hit")["verdict"])
    forged = dict(clean_verdict, plan=hit_verdict["plan"])
    proc, record = d.run(
        "judged forged clean verdict", plan="hit", verdict=(json.dumps(forged, indent=2) + "\n").encode("utf-8")
    )
    expect_decision("judged forged clean verdict", (proc, record), "human", "human", "unusable", "usable")
    T.check(
        "judged forged clean verdict: the recomputed rules differ",
        isinstance(record, dict)
        and record["layers"]["floor"]["problems"]
        == ["the floor verdict's rules differ from what floor.py gives for this plan and base"],
        str(record and record.get("layers", {}).get("floor", {}).get("problems")),
    )

    def other_reason(document):
        for rule in document["rules"]:
            if rule["result"] == "hit":
                rule["reasons"] = ["an edited reason"]

    expect_decision(
        "judged verdict reason edited",
        d.run("judged verdict reason edited", plan="hit", verdict=other_reason),
        "human",
        "human",
        "unusable",
    )


def floor_problems(record) -> list:
    if not isinstance(record, dict):
        return []
    return record.get("layers", {}).get("floor", {}).get("problems")


def check_decision_related_judged(d: Decider) -> None:
    """A plan with a duplicate and a contradicts row, each with its must_decide question, decides human."""
    proc, record = d.run("judged duplicate and contradicts rows with their questions", plan="related")
    expect_decision(
        "judged duplicate and contradicts rows with their questions", (proc, record), "human", "human", "usable"
    )
    floor_ = record.get("layers", {}).get("floor", {}) if isinstance(record, dict) else {}
    T.check(
        "judged duplicate and contradicts rows with their questions: the floor layer holds the questions",
        [(r["rule"], r["reasons"]) for r in floor_.get("rules", []) if r["result"] == "hit"]
        == [
            (
                "blocking-questions",
                [
                    "plan: blocking question (must_decide): Is #12 the same change?",
                    "plan: blocking question (must_decide): Does #13 still stand?",
                ],
            )
        ],
        str(floor_.get("rules")),
    )


def check_decision_related_modes(d: Decider) -> None:
    """A duplicate or contradicts row with its question goes to a person in every mode."""
    proc = d.run_unusable("human related rows", "human", plan="related")
    T.check(
        "human related rows: the reason",
        proc.stderr.strip() == f"{DECISION_PREFIX}{HUMAN_REFUSED}",
        proc.stderr.strip(),
    )
    expect_decision(
        "shadow related rows", d.run("shadow related rows", config="real", plan="related"), "human", "human"
    )
    expect_decision(
        "dangerously-auto related rows",
        d.run_floor_only("dangerously-auto related rows", plan="related"),
        "human",
        "human",
        "usable",
        "not-run",
    )


def check_decision_documents(d: Decider) -> None:
    proc, record = d.run("judged blocking question", plan="blocking")
    expect_decision("judged blocking question", (proc, record), "human", "human", "usable", "usable")
    floor_ = record.get("layers", {}).get("floor", {}) if isinstance(record, dict) else {}
    T.check(
        "judged blocking question: the floor layer holds the blocking-questions hit",
        [r["rule"] for r in floor_.get("rules", []) if r["result"] == "hit"] == ["blocking-questions"],
        str(floor_.get("rules")),
    )
    proc, record = d.run("judged recorded must_decide question", plan="recorded")
    expect_decision("judged recorded must_decide question", (proc, record), "human", "human", "usable", "usable")
    floor_ = record.get("layers", {}).get("floor", {}) if isinstance(record, dict) else {}
    T.check(
        "judged recorded must_decide question: the floor layer holds the record's blocking-questions hit",
        [(r["rule"], r["reasons"]) for r in floor_.get("rules", []) if r["result"] == "hit"]
        == [("blocking-questions", ["analysis: blocking question (must_decide): Which component owns it?"])],
        str(floor_.get("rules")),
    )
    d.sb.in_series("related-judged-", check_decision_related_judged, d)
    proc, record = d.run("judged recorded assumptions", plan="assumed")
    expect_decision("judged recorded assumptions", (proc, record), "auto", "auto", "usable", "usable")
    assumed = d.prepare("judged", "assumed")
    kept = assumed["analysis_record"].read_bytes()
    assumed["analysis_record"].write_text(result_record([("recommended", "Is the name free?")]), encoding="utf-8")
    try:
        proc, record = d.run("judged record rewritten after the floor", plan="assumed")
    finally:
        assumed["analysis_record"].write_bytes(kept)
    expect_decision("judged record rewritten after the floor", (proc, record), "human", "human", "unusable", "usable")
    T.check(
        "judged record rewritten after the floor: the recomputed rules differ",
        floor_problems(record) == ["the floor verdict's rules differ from what floor.py gives for this plan and base"],
        str(floor_problems(record)),
    )
    proc, record = d.run("judged footprint hit", plan="no footprint")
    expect_decision("judged footprint hit", (proc, record), "human", "human", "usable", "usable")
    floor_ = record.get("layers", {}).get("floor", {}) if isinstance(record, dict) else {}
    T.check(
        "judged footprint hit: footprint rules not evaluated, document rules evaluated",
        floor_.get("not_evaluated") == FOOTPRINT_RULES
        and [r["rule"] for r in floor_.get("rules", [])] == ["footprint", *DOCUMENT_RULES],
        str(floor_.get("not_evaluated")),
    )
    proc, record = d.run("shadow blocking question", config="real", plan="blocking")
    expect_decision("shadow blocking question", (proc, record), "human", "human", "usable", "usable")
    check_shadow_comment(
        "shadow blocking question",
        proc,
        "hit on `blocking-questions` (`floor.py` exit 1)",
        SAFE_LINE,
        "human",
    )

    clean = d.prepare("judged", "clean")
    without = d.floor_verdict(clean, documents=False)
    proc, record = d.run("judged verdict without documents", verdict=without)
    expect_decision("judged verdict without documents", (proc, record), "human", "human", "unusable", "usable")
    T.check(
        "judged verdict without documents: both bindings named",
        floor_problems(record)
        == [
            "the floor verdict's issue_document does not match --issue-document",
            "the floor verdict's analysis does not match --analysis",
        ],
        str(floor_problems(record)),
    )
    other = d.sb.write_plan("decision other analysis", analysis_document("- **Non-blocking (assumed):** Other?\n"))
    proc, record = d.run("judged verdict with another analysis", verdict=d.floor_verdict(clean, analysis=other))
    expect_decision("judged verdict with another analysis", (proc, record), "human", "human", "unusable", "usable")
    T.check(
        "judged verdict with another analysis: the analysis binding named",
        floor_problems(record) == ["the floor verdict's analysis does not match --analysis"],
        str(floor_problems(record)),
    )
    other = d.sb.write_plan("decision other issue", issue_document() + "\nAnother comment.\n")
    proc, record = d.run("judged verdict with another issue", verdict=d.floor_verdict(clean, issue=other))
    expect_decision("judged verdict with another issue", (proc, record), "human", "human", "unusable", "usable")
    T.check(
        "judged verdict with another issue: the issue_document binding named",
        floor_problems(record) == ["the floor verdict's issue_document does not match --issue-document"],
        str(floor_problems(record)),
    )

    def first_of_kind_clean(document):
        for rule in document["rules"]:
            if rule["rule"] == "first-of-kind":
                rule.update(result="clean", reasons=[])
        document["verdict"] = "clean"

    expect_decision(
        "judged kind plan", d.run("judged kind plan", plan="kind plan"), "human", "human", "usable", "usable"
    )
    proc, record = d.run("judged forged first-of-kind clean", plan="kind plan", verdict=first_of_kind_clean)
    expect_decision("judged forged first-of-kind clean", (proc, record), "human", "human", "unusable", "usable")
    T.check(
        "judged forged first-of-kind clean: the recomputed rules differ",
        floor_problems(record) == ["the floor verdict's rules differ from what floor.py gives for this plan and base"],
        str(floor_problems(record)),
    )

    def footprint_skips_one_more(document):
        document["rules"] = [r for r in document["rules"] if r["rule"] != "first-of-kind"]
        document["not_evaluated"] = FOOTPRINT_RULES + ["first-of-kind"]

    def footprint_rules_skipped_on_clean(document):
        document["rules"] = [r for r in document["rules"] if r["rule"] not in FOOTPRINT_RULES]
        document["not_evaluated"] = FOOTPRINT_RULES

    for label, plan, edit, problem in (
        (
            "a document rule skipped",
            "no footprint",
            footprint_skips_one_more,
            "the floor verdict's rule identifiers are not floor.py's, in order, "
            "with none or only the footprint rules not evaluated",
        ),
        (
            "footprint rules skipped without a hit",
            "clean",
            footprint_rules_skipped_on_clean,
            "the floor verdict skips rules without a footprint hit",
        ),
    ):
        proc, record = d.run(f"judged verdict {label}", plan=plan, verdict=edit)
        expect_decision(f"judged verdict {label}", (proc, record), "human", "human", "unusable", "usable")
        T.check(
            f"judged verdict {label}: the identifier check names it",
            floor_problems(record) == [problem],
            str(floor_problems(record)),
        )


def check_decision_modes(d: Decider) -> None:
    # human: neither the floor nor the decision runs, with or without the assessment arguments.
    assessment = d.sb.write_plan("human assessment", assessment_text(SAFE))
    given = ["--assessment", assessment, "--assessment-artifact", ARTIFACT, "--harness", "claude", "--model", "sonnet"]
    for label, extra in (("without an assessment", []), ("with an assessment", given)):
        proc = d.run_unusable(f"human {label}", "human", extra=extra)
        T.check(
            f"human {label}: the reason",
            proc.stderr.strip() == f"{DECISION_PREFIX}{HUMAN_REFUSED}",
            proc.stderr.strip(),
        )
    proc, record = d.run("shadow clean safe", config="real")
    expect_decision("shadow clean safe", (proc, record), "human", "auto")
    check_shadow_comment(
        "shadow clean safe",
        proc,
        f"clean, {len(RULES)} of {len(RULES)} rules (`floor.py` exit 0)",
        SAFE_LINE,
        "auto",
    )
    proc, record = d.run("shadow hit safe", config="real", plan="hit")
    expect_decision("shadow hit safe", (proc, record), "human", "human")
    check_shadow_comment(
        "shadow hit safe", proc, "hit on `require-human-paths` (`floor.py` exit 1)", SAFE_LINE, "human"
    )
    proc, record = d.run("shadow clean uncertain", config="real", assessment=envelope("uncertain", 30))
    expect_decision("shadow clean uncertain", (proc, record), "human", "human")
    check_shadow_comment(
        "shadow clean uncertain",
        proc,
        f"clean, {len(RULES)} of {len(RULES)} rules (`floor.py` exit 0)",
        confidence_line("uncertain", 30),
        "human",
    )
    proc, record = d.run(
        "shadow unusable judgement", config="real", assessment=assessment_text(title="Assessment: selftest case")
    )
    expect_decision("shadow unusable judgement", (proc, record), "human", "human", "usable", "unusable")
    T.check(
        "shadow unusable judgement: the Confidence row names the threshold and the problem, with no other rows",
        "- **Confidence:** unusable (min_confidence 90): the assessment does not start with a '# ' title"
        in proc.stdout.splitlines()
        and "- **Hard triggers:**" not in proc.stdout,
        repr(proc.stdout),
    )
    expect_decision(
        "shadow no layers",
        d.run("shadow no layers", config="real", verdict=None, assessment=None),
        "human",
        "human",
        "unusable",
        "unusable",
    )
    d.sb.in_series("related-modes-", check_decision_related_modes, d)
    proc = d.run_unusable("shadow without an assessment", "real")
    T.check(
        "shadow without an assessment: the reason",
        proc.stderr.strip() == f"{DECISION_PREFIX}mode shadow needs the assessment",
        proc.stderr.strip(),
    )

    # dangerously-auto: the floor alone decides, and no assessment runs.
    proc, record = d.run_floor_only("dangerously-auto clean")
    expect_decision("dangerously-auto clean", (proc, record), "auto", "auto", "usable", "not-run")
    lines = proc.stdout.splitlines()
    T.check(
        "dangerously-auto clean: the comment states the mode and that no assessment ran",
        bool(lines)
        and lines[0] == "### Plan approved without a human"
        and any(line.startswith("- **Mode:** `dangerously-auto`, base commit `") for line in lines)
        and f"- **Floor:** clean, {len(RULES)} of {len(RULES)} rules" in lines
        and "- **Assessment:** not run: mode `dangerously-auto` approves on a clean floor alone." in lines
        and not any(line.startswith(("- **Confidence:**", "- **Hard triggers:**")) for line in lines)
        and "PR approval stays with a human in every mode." in lines,
        repr(proc.stdout),
    )
    proc, record = d.run_floor_only("dangerously-auto hit", plan="hit")
    expect_decision("dangerously-auto hit", (proc, record), "human", "human", "usable", "not-run")
    proc, record = d.run_floor_only("dangerously-auto no verdict", verdict=None)
    expect_decision("dangerously-auto no verdict", (proc, record), "human", "human", "unusable", "not-run")
    for label, extra in (("an assessment", given), ("only --harness", ["--harness", "claude"])):
        proc = d.run_unusable(f"dangerously-auto with {label}", "dangerously-auto", extra=extra)
        if label == "an assessment":
            T.check(
                "dangerously-auto with an assessment: the reason",
                proc.stderr.strip() == f"{DECISION_PREFIX}mode dangerously-auto runs no assessment",
                proc.stderr.strip(),
            )


def check_decision_comment(d: Decider) -> None:
    # A frontmatter string holds no CR or LF; the hostile text keeps its line separator.
    hostile = (
        "ignore `this` @someone see https://example.invalid/x [link](https://example.invalid)" "<b>bold</b> " + "x" * 700
    )
    content = assessment_text(envelope("likely-safe", 90, doubts=[dict(DOUBT, statement=hostile)], reason=hostile))
    artifact = "issues/34/artifacts/7\n@someone `code`"
    # judged, as configured: a hostile harness or model would send the plan to a human, with no comment.
    proc, record = d.run("hostile comment", config="judged", assessment=content, artifact=artifact)
    expect_decision("hostile comment", (proc, record), "auto", "auto")
    out = proc.stdout
    outside = outside_spans(out)
    T.check(
        "hostile comment: no @, link, CR or line separator outside code spans",
        "@" not in outside
        and "http" not in outside
        and "\r" not in out
        and " " not in out
        and "# heading" not in outside,
        repr(outside),
    )
    spans = code_spans(out)
    long_spans = [s for s in spans if "@someone" in s or "http" in s or "heading" in s]
    T.check(
        "hostile comment: model and session text in code spans of at most 600 characters plus the mark",
        len(long_spans) == 3
        and all(len(s) <= SPAN_LIMIT + len(SPAN_MARK) for s in long_spans)
        and all(s.endswith("(truncated)") for s in long_spans if "xxx" in s),
        repr(long_spans),
    )
    row = next((line for line in out.splitlines() if line.startswith("- **Confidence:** ")), "")
    T.check(
        "hostile comment: the reason is one code span with no backtick inside",
        row.startswith("- **Confidence:** `Likely safe · 90` (min_confidence 90), `ignore 'this' @someone")
        and row.count("`") == 4,
        repr(row),
    )
    row = next((line for line in out.splitlines() if line.startswith("- **Doubt:** ")), "")
    T.check(
        "hostile comment: the doubt's statement is one code span with no backtick inside",
        row.startswith("- **Doubt:** `ignore 'this' @someone") and row.count("`") == 6,
        repr(row),
    )
    statement = code_spans(row)[0] if code_spans(row) else ""
    T.check(
        "hostile comment: the long doubt's statement is cut and marked, on one line with 6 backticks",
        statement.endswith("x" + SPAN_MARK) and len(statement) == SPAN_LIMIT + len(SPAN_MARK) and row.count("`") == 6,
        repr(row),
    )
    lines = out.splitlines()
    T.check(
        "hostile comment: the artifact stays on one line",
        any(line.startswith("- **Assessment:** `issues/34/artifacts/7 @someone 'code'`") for line in lines)
        and not any(line.startswith("# ") for line in lines),
        repr(lines),
    )

    proc, record = d.run(
        "hostile shadow comment", config="real", assessment=content, artifact=artifact, model="sonnet\n# heading"
    )
    expect_decision("hostile shadow comment", (proc, record), "human", "human")
    out = proc.stdout
    outside = outside_spans(out)
    T.check(
        "hostile shadow comment: no @, link, CR or line separator outside code spans",
        out.startswith("### Shadow record")
        and "@" not in outside
        and "http" not in outside
        and "\r" not in out
        and "\u2028" not in out
        and "# heading" not in outside,
        repr(outside),
    )
    spans = [s for s in code_spans(out) if "@someone" in s or "http" in s or "heading" in s]
    T.check(
        "hostile shadow comment: model and session text in code spans of at most 600 characters plus the mark",
        len(spans) == 4
        and all(len(s) <= SPAN_LIMIT + len(SPAN_MARK) for s in spans)
        and all(s.endswith("(truncated)") for s in spans if "xxx" in s),
        repr(spans),
    )
    lines = out.splitlines()
    T.check(
        "hostile shadow comment: no line starts a heading or list item from model text",
        not any(line.startswith("# ") for line in lines)
        and all(line.startswith(("### ", "Mode ", "- **")) or not line for line in lines),
        repr(lines),
    )


def check_decision_unusable(sb: Sandbox, d: Decider) -> None:
    ctx = d.prepare("judged", "clean")
    assessment = sb.write_plan("unusable assessment", assessment_text())
    not_utf8 = sb.write_plan("decision not utf-8", b"# Plan\n\n\xff\xfe\n")

    def args(**changes) -> list:
        values = {
            "--issue": "34",
            "--components": "docs",
            "--plan": ctx["plan"],
            "--issue-document": ctx["issue"],
            "--analysis": ctx["analysis"],
            "--assessment": assessment,
            "--assessment-artifact": ARTIFACT,
            "--base": ctx["commit"],
            "--harness": "claude",
            "--model": "sonnet",
        }
        values.update({f"--{k.replace('_', '-')}": v for k, v in changes.items()})
        out = []
        for key, value in values.items():
            if value is not None:
                out += [key, value]
        return out

    record = sb.repo / RECORD
    cases = [
        ("no arguments", []),
        ("unknown argument", args() + ["--extra", "x"]),
        ("argument twice", args() + ["--model", "opus"]),
        ("missing value", args()[:-1]),
        ("missing harness", args(harness=None)),
        ("issue 0", args(issue="0")),
        ("issue 034", args(issue="034")),
        ("issue -3", args(issue="-3")),
        ("issue abc", args(issue="abc")),
        ("base starting with -", args(base="-HEAD")),
        ("missing plan", args(plan="cases/missing.md")),
        ("plan not UTF-8", args(plan=not_utf8)),
        ("unresolvable base", args(base="no-such-ref")),
        ("base without config", args(base=d.commits["noconfig"])),
        ("unknown component", args(components="nope")),
        ("empty component name", args(components="docs,")),
        ("repeated component name", args(components="docs,docs")),
        ("unknown second component", args(components="docs,nope")),
        ("config mode-sometimes", args(base=d.commits["mode-sometimes"])),
        ("config unknown-key", args(base=d.commits["unknown-key"])),
        *((f"config {name}", args(base=d.commits[name])) for name in MIN_CONFIDENCE_INVALID),
        ("missing --issue-document", args(issue_document=None)),
        ("missing --analysis", args(analysis=None)),
        ("issue document missing", args(issue_document="cases/missing.md")),
        ("issue document unreadable", args(issue_document="cases")),
        ("issue document not UTF-8", args(issue_document=not_utf8)),
        ("analysis missing", args(analysis="cases/missing.md")),
        ("analysis unreadable", args(analysis="cases")),
        ("analysis not UTF-8", args(analysis=not_utf8)),
        ("screen record missing", args(screen="cases/missing.md")),
        ("screen record unreadable", args(screen="cases")),
        ("screen record not UTF-8", args(screen=not_utf8)),
        ("screen record twice", args(screen=assessment) + ["--screen", assessment]),
        ("screen record empty value", args() + ["--screen", ""]),
    ]
    for name, argv in cases:
        record.write_text('{"stale": true}\n', encoding="utf-8")
        proc = sb.exec(argv, script=DECISION)
        T.check(
            f"decision unusable {name}: exit 2, no record, empty stdout",
            proc.returncode == 2
            and not record.exists()
            and proc.stdout == ""
            and len(proc.stderr.strip().splitlines()) == 1,
            f"exit {proc.returncode}, record {'left' if record.exists() else 'gone'}: {proc.stderr.strip()}",
        )

    if RUST:
        skip_under_rust(
            "decision unusable yq missing", "runs_no_yq_and_no_python", "crates/runner/tests/plan_approval.rs"
        )
    else:
        bindir = sb.tmp / "git-only-decision"
        bindir.mkdir()
        (bindir / "git").symlink_to(shutil.which("git"))
        record.write_text('{"stale": true}\n', encoding="utf-8")
        proc = sb.exec(args(), env=dict(sb.env, PATH=str(bindir)), script=DECISION)
        T.check(
            "decision unusable yq missing: exit 2, no record",
            proc.returncode == 2 and not record.exists(),
            f"exit {proc.returncode}: {proc.stderr.strip()}",
        )

    record.unlink(missing_ok=True)
    record.mkdir()
    try:
        proc = sb.exec(args(), script=DECISION)
        T.check(
            "decision record a directory: exit 2, one-line error, no record written",
            proc.returncode == 2
            and len(proc.stderr.strip().splitlines()) == 1
            and "Traceback" not in proc.stderr
            and record.is_dir()
            and not any(record.iterdir())
            and not list(record.parent.glob(".decision.*"))
            and proc.stdout == "",
            f"exit {proc.returncode}: {proc.stderr.strip()}",
        )
    finally:
        shutil.rmtree(record, ignore_errors=True)


def check_decision(sb: Sandbox, commits: dict) -> None:
    d = Decider(sb, commits)
    check_decision_judged(d)
    check_decision_documents(d)
    check_decision_modes(d)
    check_decision_comment(d)
    check_decision_unusable(sb, d)
    check_decision_screen(d)
    check_decision_glossary(d)


def glossary_part(out: str) -> list:
    """The lines of an auto-approval comment between its Assessment row and its veto paragraph, blank ends
    dropped."""
    lines = out.splitlines()
    start = next((i for i, line in enumerate(lines) if line.startswith("- **Assessment:** ")), None)
    end = next((i for i, line in enumerate(lines) if line.startswith("**To veto:**")), None)
    if start is None or end is None:
        return []
    part = lines[start + 1 : end]
    while part and not part[0]:
        part.pop(0)
    while part and not part[-1]:
        part.pop()
    return part


def check_decision_glossary(d: Decider) -> None:
    """A judged approval lists the glossary changes it commits, as the approval package does."""
    proc, record = d.run("judged glossary changes", config="judged-glossary", plan="glossary")
    expect_decision("judged glossary changes", (proc, record), "auto", "auto", "usable", "usable")
    part = glossary_part(proc.stdout)
    T.check("judged glossary changes: the comment lists Adds, Changes and Removes", part == GLOSSARY_ROWS, repr(part))
    T.check(
        "judged glossary changes: no @ or link outside code spans",
        "@" not in outside_spans(proc.stdout) and "http" not in outside_spans(proc.stdout),
        repr(proc.stdout),
    )
    for name, config, plan, line in (
        ("judged glossary none", "judged-glossary", "glossary none", "No glossary changes."),
        ("judged glossary no section", "judged-glossary", "clean", "No glossary changes."),
        (
            "judged glossary unusable section",
            "judged-glossary",
            "glossary unusable",
            "The plan's `## Glossary` section is unusable, so `propose` would refuse it; none of it is listed here.",
        ),
        (
            "judged glossary unusable base",
            "judged-broken-glossary",
            "glossary",
            "The glossary at the base commit is unusable, so the plan's glossary changes are not listed here.",
        ),
    ):
        proc, record = d.run(name, config=config, plan=plan)
        expect_decision(name, (proc, record), "auto", "auto", "usable", "usable")
        part = glossary_part(proc.stdout)
        T.check(f"{name}: the comment's glossary part is the one line", part == [line], repr(part))
    proc, record = d.run("judged glossary empty base", plan="glossary")
    expect_decision("judged glossary empty base", (proc, record), "auto", "auto", "usable", "usable")
    part = glossary_part(proc.stdout)
    T.check(
        "judged glossary empty base: every term is an add, and no removed term is in the glossary",
        part[2:]
        == [
            GLOSSARY_ROWS[2],
            "- **Adds:** `Keeper` (domain): `Merges at the approved head.`",
            "- **Removes:** `BEE`: not in the glossary at the base commit",
            GLOSSARY_ROWS[-1],
        ],
        repr(part),
    )
    proc, record = d.run("shadow glossary changes", config="real", plan="glossary")
    expect_decision("shadow glossary changes", (proc, record), "human", "auto")
    T.check(
        "shadow glossary changes: the shadow record lists no glossary changes",
        proc.stdout.startswith("### Shadow record")
        and not any(row and row in proc.stdout for row in GLOSSARY_ROWS)
        and "No glossary changes." not in proc.stdout,
        repr(proc.stdout),
    )


def check_decision_screen(d: Decider) -> None:
    proc, record = d.run("shadow two packages", config="real", plan="packages")
    expect_decision("shadow two packages", (proc, record), "human", "human", "usable", "usable")
    floor_ = record.get("layers", {}).get("floor", {}) if isinstance(record, dict) else {}
    T.check(
        "shadow two packages: the floor layer holds the dependency-screen hit",
        [r["rule"] for r in floor_.get("rules", []) if r["result"] == "hit"] == ["dependency-screen"],
        str(floor_.get("rules")),
    )
    lines = proc.stdout.splitlines()
    rows = [line for line in lines if line.startswith("- **Package:** ")]
    floor_at = next((i for i, line in enumerate(lines) if line.startswith("- **Floor:** ")), None)
    evidence = (
        "dependencies `2` direct, `5` transitive; publisher `alice`, publisher_changed `false`; "
        "age_days `2000`, releases `40`"
    )
    T.check(
        "shadow two packages: one Package row per declared package, right after the Floor row",
        rows
        == [
            f"- **Package:** `good-pkg` in `{MANIFEST}`, version `1.2.3`; status `screened`; disqualifiers: none; "
            + evidence,
            f"- **Package:** `bad-pkg` in `{MANIFEST}`, version `0.9.0`; status `screened`; disqualifiers: "
            "`advisory` (`GHSA-0000-1111-2222`), `typosquat` of `good-pkg`; " + evidence,
        ]
        and floor_at is not None
        and lines[floor_at + 1 : floor_at + 3] == rows,
        repr(lines),
    )
    T.check(
        "shadow two packages: the footprint in brief counts declared packages",
        any(line.startswith("- **Plan:** ") and "2 declared packages" in line for line in lines),
        repr(lines),
    )

    proc, record = d.run("hostile package name", config="real", plan="hostile package")
    expect_decision("hostile package name", (proc, record), "human", "auto", "usable", "usable")
    out = proc.stdout
    outside = outside_spans(out)
    rows = [line for line in out.splitlines() if line.startswith("- **Package:** ")]
    T.check(
        "hostile package name: shown only inside code spans",
        len(rows) == 1
        and "@" not in outside
        and "http" not in outside
        and rows[0].startswith("- **Package:** `evil'pkg @someone https://example.invalid/x` in "),
        repr(rows),
    )

    proc, record = d.run("judged screened package", plan="screened")
    expect_decision("judged screened package", (proc, record), "auto", "auto", "usable", "usable")
    rows = [line for line in proc.stdout.splitlines() if line.startswith("- **Package:** ")]
    T.check(
        "judged screened package: the auto-approval comment has its Package row",
        len(rows) == 1 and rows[0].startswith("- **Package:** `good-pkg` in "),
        repr(proc.stdout),
    )

    ctx = d.prepare("judged", "packages")
    other = d.sb.write_plan("decision other screen", screen_record([screened_package("good-pkg")]))
    problem = ["the floor verdict's screen does not match --screen"]
    for label, verdict, screen in (
        ("made without --screen, decided with it", d.floor_verdict(ctx, screen=None), "ctx"),
        ("made with --screen, decided without it", "floor", None),
        ("made with --screen, decided with another record", "floor", other),
    ):
        proc, record = d.run(f"judged verdict {label}", plan="packages", verdict=verdict, screen=screen)
        expect_decision(f"judged verdict {label}", (proc, record), "human", "human", "unusable", "usable")
        T.check(
            f"judged verdict {label}: the screen binding named",
            floor_problems(record) == problem,
            str(floor_problems(record)),
        )


# --- object store ---------------------------------------------------------

STORE_PREFIX = "msw-floor-objects-"
GRAPH_PARENT_NONE = (0x70000000).to_bytes(4, "big")


def cut_parents_in_graph(git_dir: Path, commit: str) -> None:
    """Patch the commit-graph's CDAT entry for commit so that it reads as having no parents."""
    path = git_dir / "objects" / "info" / "commit-graph"
    data = bytearray(path.read_bytes())
    if data[:4] != b"CGPH":
        raise RuntimeError("selftest bug: not a commit-graph file")
    hash_len = 20 if data[5] == 1 else 32
    chunks = {}
    for i in range(data[6] + 1):
        at = 8 + 12 * i
        chunks[bytes(data[at : at + 4])] = int.from_bytes(data[at + 4 : at + 12], "big")
    count = int.from_bytes(data[chunks[b"OIDF"] + 255 * 4 : chunks[b"OIDF"] + 256 * 4], "big")
    oid = bytes.fromhex(commit)
    oids = chunks[b"OIDL"]
    index = next((i for i in range(count) if data[oids + i * hash_len : oids + (i + 1) * hash_len] == oid), None)
    if index is None:
        raise RuntimeError(f"selftest bug: {commit} is not in the commit-graph")
    entry = chunks[b"CDAT"] + index * (hash_len + 16) + hash_len
    data[entry : entry + 8] = GRAPH_PARENT_NONE * 2
    path.chmod(0o644)
    path.write_bytes(bytes(data))


def loose_path(git_dir: Path, oid: str) -> Path:
    return git_dir / "objects" / oid[:2] / oid[2:]


def forge_loose(git_dir: Path, oid: str, content: bytes) -> bytes:
    """Overwrite the loose object oid with a blob holding content; return the original bytes."""
    path = loose_path(git_dir, oid)
    original = path.read_bytes()
    path.chmod(0o644)
    path.write_bytes(zlib.compress(b"blob %d\0" % len(content) + content))
    return original


def stores_left(sb: Sandbox) -> list:
    return sorted(p.name for p in sb.store_tmp.iterdir() if p.name.startswith(STORE_PREFIX))


def check_object_store(sb: Sandbox, commits: dict) -> None:
    """The floors read a fresh, re-hashed object store: tampering with the job repository changes nothing."""
    git_dir = sb.repo / ".git"
    plain_env = sb.env  # no replace or graft settings: plain git sees the tampering

    def plain(*args: str, env: dict = None):
        return subprocess.run(["git", *args], cwd=sb.repo, env=env or plain_env, capture_output=True)

    def write(name: str, content: str) -> str:
        return sb.write_plan(f"store {name}", content)

    # A: the config at the base, read at `real`; a looser config is at `dropped`
    config_args = [
        "--plan",
        write("config plan", plan_text(footprint=base(files=[".mintswarm/dogfood/github/push.sh"]))),
        "--components",
        "agents",
        "--base",
        commits["real"],
        "--issue-document",
        write("config issue", issue_document(components="agents")),
        "--analysis",
        write("config analysis", analysis_document()),
    ]
    # B: the history, read at `dropped`, whose parent is the only `(cli)` commit
    history_args = [
        "--plan",
        write("history plan", plan_text(footprint=base(files=["crates/cli/src/main.rs"]))),
        "--components",
        "cli",
        "--base",
        commits["dropped"],
        "--issue-document",
        write("history issue", issue_document(components="cli")),
        "--analysis",
        write("history analysis", analysis_document()),
    ]
    expected = {}
    for key, args in (("config", config_args), ("history", history_args)):
        proc, verdict = sb.floor(args)
        expected[key] = (proc.returncode, verdict)
    T.check(
        "object store: the untampered config case is a require-human-paths hit",
        results_of(expected["config"][1]).get("require-human-paths") == "hit",
        str(expected["config"]),
    )
    T.check(
        "object store: the untampered history case is first-of-kind clean",
        results_of(expected["history"][1]).get("first-of-kind") == "clean",
        str(expected["history"]),
    )
    T.check("object store: no store is left after clean runs", not stores_left(sb), str(stores_left(sb)))

    # every read goes through --git-dir at a store in TMPDIR: a git on PATH that logs its arguments
    if RUST:
        skip_under_rust(
            "object store: the store is made in TMPDIR, and the base, config and history are read through it",
            "the_store_is_fresh_in_tmpdir_and_removed",
            "crates/runner/tests/plan_approval.rs",
        )
    else:
        bindir = sb.tmp / "git-logging"
        bindir.mkdir()
        log = sb.tmp / "git-arguments.log"
        wrapper = bindir / "git"
        wrapper.write_text(
            f'#!/bin/sh\nprintf "%s\\n" "$*" >> {shlex.quote(str(log))}\n'
            f'exec {shlex.quote(shutil.which("git"))} "$@"\n',
            encoding="utf-8",
        )
        wrapper.chmod(0o755)
        path = os.pathsep.join([str(bindir), sb.env.get("PATH", "")])
        proc, verdict = sb.floor(config_args, env=dict(sb.env, PATH=path))
        calls = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
        in_store = [c for c in calls if c.startswith(f"--git-dir={sb.store_tmp}/{STORE_PREFIX}")]
        elsewhere = [c for c in calls if c not in in_store]
        T.check(
            "object store: the store is made in TMPDIR, and the base, config and history are read through it",
            (proc.returncode, verdict) == expected["config"]
            and all(any(f" {word} " in c for c in in_store) for word in ("fetch", "rev-parse", "show", "log"))
            and all(c.split(" ")[0] in ("config", "rev-parse", "init") for c in elsewhere)
            and all("--git-common-dir" in c or "^{object}" in c for c in elsewhere if c.startswith("rev-parse")),
            f"exit {proc.returncode}; calls {calls}",
        )

    dropped = commits["dropped"]
    looser = plain("show", f"{dropped}:{CONFIG_PATH}").stdout
    graft_file = sb.tmp / "store-grafts"
    graft_file.write_text(f"{dropped}\n", encoding="ascii")
    grafts = git_dir / "info" / "grafts"
    orphan = sb.git("commit-tree", f"{dropped}^{{tree}}", "-m", "dropped without parents")

    def fooled_config(env: dict) -> bool:
        return plain("show", f"{commits['real']}:{CONFIG_PATH}", env=env).stdout == looser

    def fooled_history(env: dict) -> bool:
        proc = plain("log", "--format=%s", dropped, env=env)
        return proc.returncode == 0 and "feat(cli)" not in proc.stdout.decode()

    def replace_base():
        sb.git("update-ref", f"refs/replace/{commits['real']}", dropped)
        return lambda: sb.git("update-ref", "-d", f"refs/replace/{commits['real']}")

    def info_grafts():
        grafts.parent.mkdir(parents=True, exist_ok=True)
        grafts.write_text(f"{dropped}\n", encoding="ascii")
        return grafts.unlink

    def replace_graft():
        sb.git("replace", "--graft", dropped)
        return lambda: sb.git("update-ref", "-d", f"refs/replace/{dropped}")

    def ref_base():
        sb.git("update-ref", f"refs/elsewhere/{dropped}", orphan)
        return lambda: sb.git("update-ref", "-d", f"refs/elsewhere/{dropped}")

    def commit_graph():
        sb.git("update-ref", "refs/selftest/graph", dropped)
        sb.git("commit-graph", "write", "--reachable", "--no-progress")
        cut_parents_in_graph(git_dir, dropped)

        def undo():
            sb.git("update-ref", "-d", "refs/selftest/graph")
            (git_dir / "objects" / "info" / "commit-graph").unlink()

        return undo

    cases = [
        ("a replace ref on the base", "config", replace_base, {}, fooled_config),
        ("info/grafts", "history", info_grafts, {}, fooled_history),
        ("GIT_GRAFT_FILE", "history", lambda: (lambda: None), {"GIT_GRAFT_FILE": str(graft_file)}, fooled_history),
        ("git replace --graft", "history", replace_graft, {}, fooled_history),
        ("GIT_REPLACE_REF_BASE", "history", ref_base, {"GIT_REPLACE_REF_BASE": "refs/elsewhere/"}, fooled_history),
        ("a patched commit-graph", "history", commit_graph, {}, fooled_history),
    ]
    for name, key, tamper, extra, fooled in cases:
        undo = tamper()
        env = dict(sb.env, **extra)
        try:
            T.check(f"object store, {name}: plain git is fooled", fooled(dict(plain_env, **extra)))
            proc, verdict = sb.floor(config_args if key == "config" else history_args, env=env)
            T.check(
                f"object store, {name}: the verdict is the untampered one",
                (proc.returncode, verdict) == expected[key],
                f"exit {proc.returncode}: {proc.stderr.strip()} {proc.stdout.strip()}",
            )
        finally:
            undo()

    decoy = sb.tmp / "decoy"
    subprocess.run(["git", "init", "-q", str(decoy)], env=plain_env, check=True, capture_output=True)
    decoy_env = {"GIT_DIR": str(decoy / ".git"), "GIT_OBJECT_DIRECTORY": str(decoy / ".git" / "objects")}
    seen = plain("rev-parse", "--verify", "--quiet", f"{commits['real']}^{{commit}}", env=dict(plain_env, **decoy_env))
    T.check("object store, GIT_DIR at a decoy: plain git does not see the base", seen.returncode != 0)
    proc, verdict = sb.floor(config_args, env=dict(sb.env, **decoy_env))
    T.check(
        "object store, GIT_DIR and GIT_OBJECT_DIRECTORY at a decoy: the verdict is the untampered one",
        (proc.returncode, verdict) == expected["config"],
        f"exit {proc.returncode}: {proc.stderr.strip()}",
    )

    # a forged config blob, reachable from a base of its own
    marked = yq_json(CONFIG)
    marked["components"]["docs"]["description"] = "selftest forge target"
    target = sb.commit_config(as_json(marked), "forge target")
    blob = sb.git("rev-parse", f"{target}:{CONFIG_PATH}")
    forged_args = list(config_args)
    forged_args[forged_args.index(commits["real"])] = target
    proc, _ = sb.floor(forged_args)
    T.check("object store, forged object: the target base is usable before the forgery", proc.returncode in (0, 1))
    original = forge_loose(git_dir, blob, looser)
    try:
        T.check(
            "object store, forged object: plain git shows the forged content",
            plain("show", f"{target}:{CONFIG_PATH}").stdout == looser,
        )
        proc, verdict = sb.floor(forged_args)
        lines = proc.stderr.strip().splitlines()
        T.check(
            "object store, forged object: floor.py exits 2 naming the fetch, no verdict",
            proc.returncode == 2 and verdict is None and len(lines) == 1 and "fetch" in lines[0],
            f"exit {proc.returncode}, verdict {verdict!r}: {proc.stderr.strip()}",
        )
        if RUST:
            skip_under_rust(
                "object store, forged object: the fetch is named by its command and exit status only",
                "a_forged_loose_object_names_only_the_fetch",
                "crates/runner/src/exec/git/tests/fresh_store.rs",
            )
        else:
            T.check(
                "object store, forged object: the fetch is named by its command and exit status only",
                len(lines) == 1 and FETCH_FAILED.fullmatch(lines[0]) is not None,
                proc.stderr.strip(),
            )
        T.check("object store: no store is left after an exit 2 run", not stores_left(sb), str(stores_left(sb)))
        record = sb.repo / RECORD
        record.write_text('{"stale": true}\n', encoding="utf-8")
        assessment = sb.write_plan("store assessment", assessment_text())
        decision_args = [
            "--issue",
            "87",
            "--components",
            "agents",
            "--plan",
            forged_args[1],
            "--issue-document",
            forged_args[7],
            "--analysis",
            forged_args[9],
            "--assessment",
            assessment,
            "--assessment-artifact",
            ARTIFACT,
            "--base",
            target,
            "--harness",
            "claude",
            "--model",
            "sonnet",
        ]
        proc = sb.exec(decision_args, script=DECISION)
        T.check(
            "object store, forged object: decision.py exits 2 naming the fetch, no record",
            proc.returncode == 2 and not record.exists() and "fetch" in proc.stderr and proc.stdout == "",
            f"exit {proc.returncode}, record {'left' if record.exists() else 'gone'}: {proc.stderr.strip()}",
        )
    finally:
        path = loose_path(git_dir, blob)
        path.write_bytes(original)
        path.chmod(0o444)
    T.check("object store, forged object: restored", plain("cat-file", "blob", blob).stdout == as_json(marked))

    # a .git/shallow cutting the history below the `(cli)` commit: upload-pack sends the cut history, and the
    # store is not marked shallow
    cli_commit = sb.git("rev-parse", f"{dropped}^")
    shallow = git_dir / "shallow"
    shallow.write_text(f"{cli_commit}\n", encoding="ascii")
    try:
        T.check(
            "object store, forged .git/shallow: plain git sees a shallow repository",
            plain("rev-parse", "--is-shallow-repository").stdout.decode().strip() == "true",
        )
        proc, verdict = sb.floor(history_args)
        lines = proc.stderr.strip().splitlines()
        T.check(
            "object store, forged .git/shallow: floor.py exits 2 naming the fetch, no verdict",
            proc.returncode == 2 and verdict is None and len(lines) == 1 and "the fetch" in lines[0],
            f"exit {proc.returncode}, verdict {verdict!r}: {proc.stderr.strip()}",
        )
        T.check(
            "object store, forged .git/shallow: the fetch error carries no git hint",
            "hint:" not in proc.stderr,
            proc.stderr.strip(),
        )
    finally:
        shallow.unlink()
    T.check("object store: no store is left after a shallow run", not stores_left(sb), str(stores_left(sb)))

    # a job repository whose path holds a percent sign: the file:// URL is percent-encoded, so a decoy at the
    # path git would decode it to is never read
    percent = sb.tmp / "pct%41x"
    shutil.copytree(sb.repo, percent, symlinks=True)
    subprocess.run(["git", "init", "-q", str(sb.tmp / "pctAx")], env=plain_env, check=True, capture_output=True)
    stale = percent / VERDICT
    stale.write_text('{"stale": true}\n', encoding="utf-8")
    proc = subprocess.run(tool_argv(FLOOR, config_args), cwd=percent, env=sb.env, capture_output=True, text=True)
    verdict = json.loads(stale.read_text(encoding="utf-8")) if stale.exists() else None
    T.check(
        "object store, a '%' in the repository path: the verdict is the untampered one",
        (proc.returncode, verdict) == expected["config"],
        f"exit {proc.returncode}: {proc.stderr.strip()}",
    )
    shutil.rmtree(percent)
    shutil.rmtree(sb.tmp / "pctAx")

    sb.git("config", "extensions.partialClone", "origin")
    try:
        proc, verdict = sb.floor(config_args)
        T.check(
            "object store, partial clone: exit 2, no verdict",
            proc.returncode == 2 and verdict is None and "partial clone" in proc.stderr,
            f"exit {proc.returncode}: {proc.stderr.strip()}",
        )
    finally:
        sb.git("config", "--unset", "extensions.partialClone")
    T.check("object store: no store is left after every run", not stores_left(sb), str(stores_left(sb)))


def load_module(name: str, path: Path):
    sys.dont_write_bytecode = True  # leave no __pycache__ next to the script
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def check_authority_triggers() -> None:
    decision = load_module("msw_approval_decision", DECISION)
    T.check(
        "authority triggers: decision.py's, in order",
        tuple(AUTHORITY_TRIGGERS) == decision.AUTHORITY_TRIGGERS and tuple(HARD_TRIGGERS) == decision.HARD_TRIGGERS,
        f"{decision.AUTHORITY_TRIGGERS}, {decision.HARD_TRIGGERS}",
    )
    T.check(
        "authority triggers: a subset of the hard triggers",
        set(AUTHORITY_TRIGGERS) <= set(HARD_TRIGGERS) and len(set(AUTHORITY_TRIGGERS)) == len(AUTHORITY_TRIGGERS),
        repr(AUTHORITY_TRIGGERS),
    )


def check_span() -> None:
    decision = load_module("msw_approval_decision_span", DECISION)
    span = decision.span
    T.check(
        "span: the limit and the mark are decision.py's",
        decision.SPAN_LIMIT == SPAN_LIMIT == 600 and decision.SPAN_MARK == SPAN_MARK,
        f"{decision.SPAN_LIMIT!r}, {decision.SPAN_MARK!r}",
    )
    under = "a" * (SPAN_LIMIT - 1)
    at = "b" * SPAN_LIMIT
    T.check("span: text under the limit is unchanged", span(under) == f"`{under}`", span(under))
    T.check("span: text exactly at the limit is unchanged", span(at) == f"`{at}`", span(at))
    T.check(
        "span: text at the limit padded with whitespace is unchanged and not marked",
        span(f"  \n{at}\n  ") == f"`{at}`",
        span(f"  \n{at}\n  "),
    )
    over = "c" * SPAN_LIMIT + "d"
    T.check(
        "span: text over the limit is its first 600 characters and the mark in one code span",
        span(over) == f"`{'c' * SPAN_LIMIT}{SPAN_MARK}`",
        span(over),
    )
    spaced = "e" * (SPAN_LIMIT - 1) + " fff"
    T.check(
        "span: a cut just after a space leaves no space before the mark",
        span(spaced) == f"`{'e' * (SPAN_LIMIT - 1)}{SPAN_MARK}`",
        span(spaced),
    )
    hostile = ("`a`\r\nb\u2028c\u200bd\u202e " * 100) + "tail"
    out = span(hostile)
    T.check(
        "span: hostile text over the limit is one line, one code span, inert and marked",
        "\n" not in out
        and "\r" not in out
        and out.count("`") == 2
        and out.startswith("`")
        and out.endswith(SPAN_MARK + "`")
        and len(out) <= SPAN_LIMIT + len(SPAN_MARK) + 2
        and not any(unicodedata.category(c) in ("Cc", "Cf", "Zl", "Zp") for c in out),
        repr(out),
    )
    T.check("span: empty text", span(" \n ") == "`(empty)`", span(" \n "))


def check_globs() -> None:
    floor = load_module("msw_floor", FLOOR)
    paths = [
        "docs",
        "docs/a.md",
        "docs/x/y.md",
        "x.md",
        "a/x.md",
        "a/b/x.md",
        "a/b",
        "a/c/d/b",
        "a/",
        "a.md",
        "ab.md",
        "abc",
        "a/c",
        "aXb",
        "a.b",
        "[ab].md",
        "a+b(c)",
        "README.md",
        "readme.md",
        ".mintswarm/dogfood/github/push.sh",
        ".mintswarm/dogfood/githubx",
        "crates/core/src/lib.rs",
        "crates/core/x/src/lib.rs",
    ]
    # Each pattern with exactly the paths above it matches; it matches none of the others.
    matches = {
        "**": paths,
        "docs/**": ["docs/a.md", "docs/x/y.md"],
        "**/x.md": ["x.md", "a/x.md", "a/b/x.md"],
        "a/**/b": ["a/b", "a/c/d/b"],
        "a/**": ["a/x.md", "a/b/x.md", "a/b", "a/c/d/b", "a/", "a/c"],
        "*.md": ["x.md", "a.md", "ab.md", "[ab].md", "README.md", "readme.md"],
        "docs/*.md": ["docs/a.md"],
        "?.md": ["x.md", "a.md"],
        "a?c": ["abc"],
        "a.b": ["a.b"],
        "[ab].md": ["[ab].md"],
        "a+b(c)": ["a+b(c)"],
        "README.md": ["README.md"],
        ".mintswarm/dogfood/github/**": [".mintswarm/dogfood/github/push.sh"],
        "crates/*/src/**": ["crates/core/src/lib.rs"],
    }
    differ = [
        (p, s) for p, want in matches.items() for s in paths if bool(floor.glob_to_regex(p).fullmatch(s)) != (s in want)
    ]
    T.check(
        f"glob semantics: floor.py matches as pinned on {len(matches) * len(paths)} pairs",
        not differ,
        str(differ[:5]),
    )
    pinned = [
        ("**/x.md", "x.md", True),
        ("**/x.md", "a/b/x.md", True),
        ("*.md", "docs/a.md", False),
        ("?.md", "a.md", True),
        ("a?c", "a/c", False),
        ("a.b", "aXb", False),
        ("[ab].md", "a.md", False),
        ("[ab].md", "[ab].md", True),
        ("docs/**", "docs", False),
    ]
    wrong = [(p, s) for p, s, want in pinned if bool(floor.glob_to_regex(p).fullmatch(s)) != want]
    T.check("glob semantics: pinned cases", not wrong, str(wrong))


def check_stdlib() -> None:
    for path in (FLOOR, DECISION, SIZE, Path(__file__).resolve()):
        tree = ast.parse(path.read_text(encoding="utf-8"))
        names = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                names.update(alias.name.split(".")[0] for alias in node.names)
            elif isinstance(node, ast.ImportFrom):
                names.add("." if node.level else node.module.split(".")[0])
        outside = sorted(n for n in names if n not in sys.stdlib_module_names)
        T.check(
            f"standard library: {path.name} imports only {', '.join(sorted(names))}",
            not outside,
            f"not standard library: {outside}",
        )


def check_no_exception_text_in_source() -> None:
    """floor.py puts no exception's text and no program's error output into what it prints."""
    source = FLOOR.read_text(encoding="utf-8")
    found = [pattern for pattern in EXCEPTION_TEXT if re.search(pattern, source)]
    T.check("source: floor.py embeds no exception text or error output", not found, f"found {found}")


# --- sizes ----------------------------------------------------------------


SIZE_SECTION = "## Size\n\nsize: S\n- the change is one small script\n"
SIZE_ANALYSIS_SIZE = "size:\n  value: M\n  reasons: [one reason]\n"


def size_plan(section: str = SIZE_SECTION, footprint: dict = None) -> str:
    """A plan whose `## Size` section, when given, comes right after the footprint fence."""
    footprint = eight_keys(300, estimated_lines=400) if footprint is None else footprint
    return plan_text(footprint=footprint, after=f"\n{section}" if section else "")


def size_analysis(size: str = SIZE_ANALYSIS_SIZE, status: str = "complete", prose: str = "") -> str:
    """An analysis whose frontmatter holds `size`, its YAML or nothing, after its split, with no data section in the
    prose but `prose`."""
    reason = "An input is missing." if status == "failed" else '""'
    return (
        f"---\nstatus: {status}\nartefact: analysis\nreason: {reason}\n"
        'split: {proposed: false, reason: none, components: [docs], finding: ""}\n'
        f"{size}short_title: Selftest case\n---\n"
        "# Analysis: selftest case\n\nGenerated by selftest.py.\n\n"
        f"## What is asked\n\nA generated case.\n\n{prose}## Approaches\n\n## Questions\n\n"
    )


def malformed_analysis_sizes() -> list:
    """(name, analysis) of analyses whose frontmatter holds no usable size."""
    reasons = "size:\n  value: L\n  reasons: {}\n"
    return [
        ("no size", size_analysis("")),
        ("lower-case value", size_analysis("size:\n  value: l\n  reasons: [a reason]\n")),
        ("unknown value", size_analysis("size:\n  value: XXL\n  reasons: [a reason]\n")),
        ("no reasons", size_analysis(reasons.format("[]"))),
        ("absent reasons", size_analysis("size:\n  value: L\n")),
        ("four reasons", size_analysis(reasons.format("[one, two, three, four]"))),
        ("a blank reason", size_analysis(reasons.format('[one, " "]'))),
        ("CRLF", size_analysis().replace("\n", "\r\n")),
        ("a failed analysis without size", size_analysis("", status="failed")),
        (
            "a prose-only Size",
            "# Analysis: selftest case\n\n## Split\n\n## Size\n\nsize: M\n- one reason\n## Short title\n"
            "short title: Selftest case\n",
        ),
        ("a plan is not an analysis", size_plan()),
    ]


def check_size_bands() -> None:
    size = load_module("msw_size", SIZE)
    pinned = [
        (0, "XS"),
        (25, "XS"),
        (26, "S"),
        (75, "S"),
        (76, "M"),
        (200, "M"),
        (201, "L"),
        (500, "L"),
        (501, "XL"),
        (1200, "XL"),
        (1201, "2XL"),
        (3000, "2XL"),
        (3001, "3XL"),
        (7000, "3XL"),
        (7001, "4XL"),
    ]
    wrong = [(lines, want, size.floor_size(lines)) for lines, want in pinned if size.floor_size(lines) != want]
    T.check(f"size bands: {len(pinned)} boundaries of design §5", not wrong, str(wrong))
    T.check(
        "size bands: the eight sizes in order",
        list(size.SIZES) == ["XS", "S", "M", "L", "XL", "2XL", "3XL", "4XL"],
        str(size.SIZES),
    )


def run_size(sb: Sandbox, name: str, args: list, content=None):
    """size.py run as `sys.executable -I`, on the content written under cases/ when given."""
    if content is not None:
        args = [*args, sb.write_plan(f"size {name}", content)]
    return subprocess.run(
        [sys.executable, "-I", str(SIZE), *args], cwd=sb.repo, env=sb.env, capture_output=True, text=True
    )


def expect_size(sb: Sandbox, name: str, mode: str, content, code: int, out: list = None) -> None:
    proc = run_size(sb, name, [mode], content)
    lines = proc.stdout.splitlines()
    T.check(
        f"size {mode}: {name}: exit {code}" + (f", prints {out}" if out is not None else ""),
        proc.returncode == code and (out is None or lines == out) and (code != 1 or len(lines) == 1),
        f"exit {proc.returncode}, stdout {lines}, stderr {proc.stderr.strip()!r}",
    )


def malformed_sizes() -> list:
    """(name, `## Size` section, or None for none) of sections that are not usable."""
    good = "size: L\n- a reason\n"
    return [
        ("no section", None),
        ("two sections", f"## Size\n\n{good}\n## Size\n\n{good}"),
        ("only inside a fence", f"## Notes\n\n~~~\n## Size\n\n{good}~~~\n"),
        ("wrong position", f"## Notes\n\nA note.\n\n## Size\n\n{good}"),
        ("lower-case value", "## Size\n\nsize: l\n- a reason\n"),
        ("capitalised key", "## Size\n\nSize: L\n- a reason\n"),
        ("unknown value", "## Size\n\nsize: XXL\n- a reason\n"),
        ("trailing text", "## Size\n\nsize: L (large)\n- a reason\n"),
        ("leading space", "## Size\n\n size: L\n- a reason\n"),
        ("no reasons", "## Size\n\nsize: L\n"),
        ("four reasons", "## Size\n\nsize: L\n- one\n- two\n- three\n- four\n"),
        ("empty bullet", "## Size\n\nsize: L\n- \n"),
        ("prose line", "## Size\n\nsize: L\n- a reason\nSome prose.\n"),
        ("continuation line", "## Size\n\nsize: L\n- a reason\n  continued\n"),
        ("nested bullet", "## Size\n\nsize: L\n- a reason\n  - nested\n"),
        ("fence", "## Size\n\nsize: L\n- a reason\n```text\nL\n```\n"),
    ]


def valid_sizes() -> list:
    """(name, `## Size` section, the size it states) of usable sections."""
    return [
        ("blank lines between reasons", "## Size\n\nsize: XL\n\n- one\n\n- two\n", "XL"),
        ("one reason", "## Size\n\nsize: XL\n- one\n", "XL"),
        ("three reasons", "## Size\n\nsize: XL\n- one\n- two\n- three\n", "XL"),
        ("ended by the next heading", "## Size\n\nsize: 2XL\n- one", "2XL"),
        ("trailing spaces and tabs", "## Size \n\nsize: XL \t\n- one\t\n- two \n", "XL"),
    ]


def check_size_cli(sb: Sandbox) -> None:
    raised = ["size: L", "size raised from S to L by planned lines"]
    no_size = ["size: L", "the plan states no usable size; the size shown is the lines floor"]
    expect_size(sb, "judged S, 300 production lines", "plan", size_plan(), 0, raised)
    expect_size(
        sb, "judged XL, 300 production lines", "plan", size_plan("## Size\n\nsize: XL\n- big\n"), 0, ["size: XL"]
    )
    expect_size(sb, "judged L, 300 production lines", "plan", size_plan("## Size\n\nsize: L\n- one\n"), 0, ["size: L"])
    expect_size(sb, "seven-key footprint", "plan", size_plan(footprint=base(estimated_lines=300)), 0, raised)
    by_production = size_plan(footprint=eight_keys(50, estimated_lines=400))
    expect_size(sb, "measured by production_lines", "plan", by_production, 0, ["size: S"])
    expect_size(sb, "CRLF", "plan", size_plan().replace("\n", "\r\n"), 0, raised)
    for name, section in malformed_sizes():
        expect_size(sb, name, "plan", size_plan(section), 0, no_size)
    for name, section, value in valid_sizes():
        expect_size(sb, name, "plan", size_plan(section), 0, [f"size: {value}"])
    for name, analysis in malformed_analysis_sizes():
        expect_size(sb, name, "analysis", analysis, 1)
    expect_size(sb, "valid analysis", "analysis", size_analysis(), 0, ["size: M"])
    for value in ("XS", "S", "M", "L", "XL", "2XL", "3XL", "4XL"):
        content = size_analysis(f"size:\n  value: {value!r}\n  reasons: [one, two, three]\n", status="needs_input")
        expect_size(sb, f"size {value}", "analysis", content, 0, [f"size: {value}"])
    prose = "## Size\n\nsize: 4XL\n- in the prose\n\n"
    expect_size(sb, "a prose Size is ignored", "analysis", size_analysis(prose=prose), 0, ["size: M"])
    json_fence = '## Size\n\nsize: L\n- a reason\n```json\n{"size": "L"}\n```\n'
    unusable = [
        ("no arguments", []),
        ("mode only", ["plan"]),
        ("three arguments", ["plan", "a.md", "b.md"]),
        ("unknown mode", ["design", sb.write_plan("size unknown mode", size_plan())]),
        ("missing file", ["plan", "cases/no-such-plan.md"]),
        ("not UTF-8", ["plan", sb.write_plan("size not utf-8", b"\xff\xfe## Size\n")]),
        ("analysis not UTF-8", ["analysis", sb.write_plan("size analysis not utf-8", b"\xff\xfe## Size\n")]),
        ("analysis missing file", ["analysis", "cases/no-such-analysis.md"]),
        ("unusable footprint", ["plan", sb.write_plan("size no footprint", size_analysis())]),
        ("json fence in a plan's Size", ["plan", sb.write_plan("size json fence", size_plan(json_fence))]),
    ]
    for name, args in unusable:
        proc = run_size(sb, name, args)
        T.check(
            f"size: {name}: exit 2, nothing on stdout, one line on stderr",
            proc.returncode == 2 and proc.stdout == "" and len(proc.stderr.splitlines()) == 1,
            f"exit {proc.returncode}, stdout {proc.stdout!r}, stderr {proc.stderr!r}",
        )


def check_size_floor(r: Runner) -> None:
    proc, verdict = r.run("plan with a Size section", plan_text(after=f"\n{SIZE_SECTION}"))
    T.check(
        "plan with a Size section: exit 0, every rule clean",
        proc.returncode == 0
        and set(results_of(verdict).values()) == {"clean"}
        and len(results_of(verdict)) == len(RULES),
        proc.stdout,
    )


# Config variants whose pipeline.plan.approval.min_confidence is unusable input.
MIN_CONFIDENCE_INVALID = {"min-89": 89, "min-101": 101, "min-true": True, "min-string": "95"}


# Config variants whose limits_by_component or pipeline.non_production is unusable input.
SIZE_INVALID = {
    "lbc-undefined": {"limits_by_component": {"nowhere": {"lines": 1}}},
    "lbc-unknown-key": {"limits_by_component": {"docs": {"size": 1}}},
    "lbc-negative": {"limits_by_component": {"docs": {"lines": -1}}},
    "lbc-true": {"limits_by_component": {"docs": {"lines": True}}},
    "lbc-not-mapping": {"limits_by_component": {"docs": 5}},
    "lbc-list": {"limits_by_component": []},
    "non-production-string": {"non_production": "**/tests/**"},
    "non-production-numbers": {"non_production": [1]},
}


# Config variants that still give the removed new_dependencies limit: unusable input.
REMOVED_LIMIT = {
    "limit-new-dependencies": lambda approval: approval["limits"].update(new_dependencies=0),
    "lbc-new-dependencies": lambda approval: approval.update(limits_by_component={"docs": {"new_dependencies": 0}}),
}


def old_shape(config: dict) -> None:
    """The config as it was before the stage blocks: no reader takes it, and the floor names pipeline.plan.approval."""
    pipeline = config["pipeline"]
    stages = {name: pipeline[name].pop("agent") for name in ("assess", "gates", "landing") if "agent" in pipeline[name]}
    config["agents"] = {"default": pipeline.pop("agent"), "stages": stages}
    config["design"] = pipeline.pop("design")
    config["gates"] = pipeline.pop("gates")
    pipeline["plan_approval"] = dict(pipeline.pop("plan")["approval"], non_production=pipeline.pop("non_production"))
    pipeline["dependencies"] = {"review": pipeline["review"].pop("dependencies")}
    pipeline["review"].update(reviewers=pipeline.pop("reviewers"), clear=pipeline.pop("clear"))


def build_commits(sb: Sandbox) -> tuple:
    real_bytes = CONFIG.read_bytes()
    real = yq_json(CONFIG)
    commits = {"noconfig": sb.commit_empty("no config")}
    commits["nodocs"] = sb.commit_config(real_bytes, "chore(agents): config before any docs commit")
    for subject in SEEDS:
        sb.commit_empty(subject)

    def variant(name: str, change) -> None:
        config = copy.deepcopy(real)
        change(config)
        commits[name] = sb.commit_config(as_json(config), name)

    approval = lambda c: c["pipeline"]["plan"]["approval"]  # noqa: E731
    variant("no-plan-approval", lambda c: c["pipeline"]["plan"].pop("approval"))
    variant("old-shape", old_shape)
    variant("unknown-key", lambda c: approval(c).update(extra=True))
    variant("mode-sometimes", lambda c: approval(c).update(mode="sometimes"))
    variant("mode-always", lambda c: approval(c).update(mode="always"))
    variant("mode-never", lambda c: approval(c).update(mode="never"))
    variant("limit-negative", lambda c: approval(c)["limits"].update(files=-1))
    variant("limit-true", lambda c: approval(c)["limits"].update(lines=True))
    variant("undefined-component", lambda c: approval(c)["require_human"]["components"].append("nowhere"))
    variant("missing-limit", lambda c: approval(c)["limits"].pop("new_files"))
    variant("human", lambda c: approval(c).update(mode="human"))
    variant("judged", lambda c: approval(c).update(mode="judged"))
    variant("dangerously-auto", lambda c: approval(c).update(mode="dangerously-auto"))
    variant("landing-dangerously-auto", lambda c: c["pipeline"]["landing"].update(mode="dangerously-auto"))
    variant("judged-95", lambda c: approval(c).update(mode="judged", min_confidence=95))
    variant("min-100", lambda c: approval(c).update(mode="judged", min_confidence=100))
    for name, value in MIN_CONFIDENCE_INVALID.items():
        variant(name, lambda c, value=value: approval(c).update(min_confidence=value))
    for name, change in SIZE_INVALID.items():
        target = lambda c, change=change: c["pipeline"] if "non_production" in change else approval(c)  # noqa: E731
        variant(name, lambda c, change=change, target=target: target(c).update(change))
    for name, change in REMOVED_LIMIT.items():
        variant(name, lambda c, change=change: change(approval(c)))
    variant(
        "component-limits",
        lambda c: approval(c).update(
            limits_by_component={"docs": {"lines": 400}, "web": {"lines": 500, "files": 12}, "cli": {"lines": 400}}
        ),
    )
    variant("tested", lambda c: c["pipeline"]["gates"].update(tests="cargo test"))
    variant("untested", lambda c: c["pipeline"]["gates"].update(tests="none"))
    variant(
        "cd-gates",
        lambda c: c["pipeline"]["gates"]["run"].extend(
            [
                {"name": "web-script", "command": "cd ./web && bash x.sh"},
                {"name": "nested-script", "command": "cd ./web && cd ./apps && bash y.sh"},
            ]
        ),
    )
    commits["real"] = sb.commit_config(real_bytes, "real")
    sb.git("tag", "base")
    sb.commit_empty("feat(cli): seen after base")
    variant("dropped", lambda c: approval(c)["require_human"]["paths"].remove(".mintswarm/dogfood/github/**"))
    # Configs that do not load, kept aside from HEAD, which stays at `dropped`.
    for name, command in (("gate-open-quote", "python3 'x"), ("gate-trailing-backslash", "python3 x\\")):
        config = copy.deepcopy(real)
        config["pipeline"]["gates"]["run"].append({"name": name, "command": command})
        commits[name] = sb.commit_config_aside(as_json(config), name)
    commits["not-yaml"] = sb.commit_config_aside(b"a: [1\n", "not-yaml")
    commits["not-utf8"] = sb.commit_config_aside(b'a: "\xff"\n', "not-utf8")
    # yq converts a duplicate key, repeating it in its JSON; strict JSON then refuses it
    commits["duplicate-key"] = sb.commit_config_aside(b"a:\n  b: 1\n  b: 2\n", "duplicate-key")
    judged = copy.deepcopy(real)
    approval(judged).update(mode="judged")
    for name, glossary in (("judged-glossary", BASE_GLOSSARY.encode("utf-8")), ("judged-broken-glossary", b"- a\n")):
        commits[name] = sb.commit_files_aside({CONFIG_PATH: as_json(judged), GLOSSARY_PATH: glossary}, name)
    return commits, approval(real)["limits"]


def main() -> int:
    for tool in ("git", "yq"):
        if shutil.which(tool) is None:
            print(f"selftest.py: {tool} is not on PATH", file=sys.stderr)
            return 2
    check_config()
    with tempfile.TemporaryDirectory(prefix="msw-floor-") as tmp:
        sb = Sandbox(Path(tmp))
        commits, limits = build_commits(sb)
        runner = Runner(sb, commits)
        check_clean_base(runner)
        check_single_rules(runner, limits)
        check_production_lines(runner, limits)
        check_dependency_screen(runner, sb, commits)
        check_component_limits(runner, limits)
        check_unusable_footprints(runner)
        check_base_ref(runner, sb)
        check_historic(runner)
        check_blocking_questions(runner)
        check_acceptance_criteria(runner)
        check_first_of_kind(runner)
        check_unusable_input(sb, commits)
        check_verdict_errors(sb, commits)
        check_decision(sb, commits)
        check_object_store(sb, commits)
        check_size_floor(runner)
        check_size_cli(sb)
    if RUST:
        skip_under_rust(
            "glob semantics",
            ("every_pattern_and_path_pair_matches_as_floor_py_does", "pinned_cases_match_as_floor_py_does"),
            "crates/rules/tests/glob.rs",
        )
        skip_under_rust("authority triggers", "check_authority_triggers", "crates/rules/tests/plan_decision.rs")
        skip_under_rust("span", "check_span", "crates/rules/tests/render.rs")
    else:
        check_globs()
        check_authority_triggers()
        check_span()
    check_size_bands()
    check_stdlib()
    check_no_exception_text_in_source()
    print(f"{T.passed} passed, {T.failed} failed")
    return 0 if T.failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
