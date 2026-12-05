#!/usr/bin/env python3
"""Check a plan and its documents against the deterministic floor of plan approval.

    floor.py --plan PATH --components NAMES --base REF
             [--issue-document PATH] [--analysis PATH] [--screen PATH]

Dogfooding stand-in for the control plane's plan-approval floor, the
deterministic rules that run on a plan before the approval decision. Every
hit sends the plan to a human; a clean verdict only means that no rule
written here objects. Paths are relative to the working directory, which is
the worktree root. --plan, --components and --base are required, and
--issue-document, --analysis and --screen optional; each is given at most
once, as `--name value`. Anything else, an empty value, a value that is an
argument name or a REF starting with `-` is unusable input. A document that
is not given is a hit of each rule that reads it. The first action is to
delete any stale .mintswarm/job/outputs/floor.json; when that fails, the
input is unusable.

Inputs:

- PATH, the plan, read as UTF-8. Its footprint is the `## Footprint` section
  (see the plan stage): a single "```json" block holding
  {"footprint": {"files", "new_files", "estimated_lines", "new_dependencies",
  "external_steps", "gate_changes", "overridden_assumptions"}}, keys in that
  order, or the same with "production_lines" right after "estimated_lines".
  A footprint without it reads as one whose production_lines is
  estimated_lines.
- NAMES, the issue's components, comma-separated in the issue's order.
- REF, the base ref. The configuration is .mintswarm/config.yaml at the
  commit REF resolves to, read with `git show` and converted with
  `yq -p=yaml -o=json`. The worktree's config is never opened, so a change
  to it in the branch under review cannot loosen the floor. The history is
  the subject of every commit reachable from that commit, read with
  `git -c log.showSignature=false log -z --format=%s`.

The base commit, the config at it and the history are read from an object
store made for this run, never from the job repository's own objects:

- every git command runs with a neutral environment: no system or global
  config, no config, external-diff or diff options passed through the
  environment, none of the variables that point git at another repository
  or object directory (GIT_DIR, GIT_OBJECT_DIRECTORY,
  GIT_ALTERNATE_OBJECT_DIRECTORIES and the rest), replace objects, grafts
  and the commit-graph off (GIT_NO_REPLACE_OBJECTS, GIT_GRAFT_FILE at the
  null device, core.commitGraph=false), git's grafts deprecation hint off
  (advice.graftFileDeprecated=false) and no lazy fetch;
- a repository whose config makes it a partial clone is refused;
- REF is resolved in the job repository with
  `git rev-parse --verify REF^{object}`, without peeling, to the full id
  of an object the job repository holds;
- a fresh bare repository is made with `tempfile.mkdtemp` (prefix
  `msw-floor-objects-`) in the system temp directory, outside every
  worktree, and filled by a protocol v2 `git fetch` of that id over
  `file://` from the job repository's git directory, its upload-pack run
  with replace objects, grafts and the commit-graph off. The receiving side
  hashes every object it is sent, so a forged object fails the fetch. Its
  connectivity check does not cover a history the job repository's own
  .git/shallow cuts short, so the store is refused if it is shallow, and
  then every object reachable from the fetched id is walked in it
  (`git rev-list --objects`): an object missing from the store fails the
  fetch too, named by its command and exit status;
- the id is peeled to its commit in that store, and every later read runs
  as `git --git-dir=<store>`; the store is deleted when the run ends,
  whatever its outcome.

The trust boundary that remains: ref names and any revision syntax in REF
are resolved in the job repository, whose refs the stages can write; the
store sits in the system temp directory under the same account, so the
stages cannot write it by convention only (and a killed run leaves it
behind); and a stage that forges any object in the history makes every
run exit 2, which counts as a human decision.
- The PATH given to --issue-document, the issue document (the job's
  .mintswarm/job/inputs/issue.md), and the PATH given to --analysis, the
  analysis, both read as UTF-8. Only the issue document's lines before its
  first `## Comments` heading are read, so headings in comments do nothing.
- The PATH given to --screen, the session's screen record of the plan's
  declared packages (the assess job's .mintswarm/job/outputs/screen.json,
  from .mintswarm/dogfood/dependencies/screen.py), read as UTF-8. The floor
  stays offline: it only reads the record the session made.
- The result records of the analysis and the plan, read as UTF-8 when they
  exist: the file beside the PATH given to --analysis, and the one beside
  the plan's PATH, each named as .mintswarm/dogfood/save-output.py names
  it (`<name>.md` becomes `<name>.result.json`, any other name gets
  `.result.json` appended). A document without one has its questions read
  from its frontmatter header.
  The records are not bound in the verdict: decision.py reads them again
  from the same place and recomputes the rules.

Sections of the documents and the plan are found outside fenced blocks: a
fence opens on a line whose first non-space characters are 3 or more
backticks or tildes, and closes on a line of only the same character, at
least as long. A section starts at a `## <title>` line (trailing whitespace
ignored) and runs to the next `## ` or `# ` heading. A section a rule reads
that is missing or appears more than once is a hit of that rule.

The configuration is validated; any failure is unusable input: `components`
maps names to mappings whose optional `paths` is a list of globs; `shared`
is absent or a list of globs; `pipeline.plan`, when present, is a mapping or
null, and `pipeline.plan.approval` has `mode` (`human`,
`shadow`, `judged` or `dangerously-auto`; the old `always` and `never` are
refused with the name that replaced each), `limits` with exactly the non-negative
integers `files`, `lines` and `new_files`, optionally `require_human`, with
optional lists `components` (each defined) and `paths` (globs), and
optionally `min_confidence`, an integer (not a boolean) from 90 to 100, the
auto-approval confidence the decision requires under `judged`, 90 when
absent, and optionally `limits_by_component`, mapping defined components to
mappings with some of the keys of `limits`, each a non-negative integer (not
a boolean), which replace the flat `limits` value key by key for that
component; `pipeline.non_production` is absent or a list of globs matching
the paths whose lines are not production lines (when absent:
`**/tests/**`, `**/*selftest*`, `**/test_*.py`, `**/*_test.*`,
`**/*.test.*`, `**/*.spec.*`, `**/fixtures/**`, `**/Cargo.lock` and
`**/pnpm-lock.yaml`); `pipeline.gates` is absent, null or a mapping, whose
`tests` is absent or a string and whose `run` is absent or a list of
mappings with a `command` string that shlex can split. Each of
NAMES must be non-empty, given once and a defined component, checked in
that order.

A glob matches the whole path: `**` matches anything including `/`, `**/`
zero or more directories, `*` anything within one segment, `?` one
character other than `/`; everything else is literal.

Rules, evaluated in this order. The declared paths are `files` plus each
new dependency's `manifest`.

  footprint                  the footprint is missing, misplaced, not strict
                             JSON (no duplicate keys, NaN or Infinity, no
                             integer outside i64 and u64, no nesting deeper
                             than 512), not
                             of the shape above (lists without null or
                             repeated values, `estimated_lines` an integer
                             of 0 or more, `production_lines` an integer
                             from 0 to `estimated_lines`, never a boolean,
                             `files` not empty, every
                             `new_files` path in `files`)
                             or declares a path that is empty, absolute,
                             starts with `./`, ends with `/`, has an empty,
                             `.` or `..` segment, a control character, `\\`,
                             `*`, `?`, `[` or `]`, or is under .mintswarm/job/
  require-human-paths        a declared path matches require_human.paths,
                             compared case-insensitively
  require-human-components   one of NAMES is in require_human.components, or
                             a declared path is in the paths of one of them,
                             compared case-insensitively
  component-scope            a declared path is in neither the paths of any
                             of NAMES nor `shared`
  no-component               a declared path is in no component's paths and
                             not in `shared`
  limit-files                len(files) is over limits.files
  limit-lines                production_lines (which leave out comment-only
                             lines) is over limits.lines; the reason names
                             them production_lines when they are below
                             estimated_lines or a path in `files` matches
                             `non_production`, and lines otherwise
  limit-new-files            len(new_files) is over limits.new_files
  dependency-screen          new_dependencies is not empty and no --screen
                             is given; or the screen record is not usable
                             (below), named by a fixed cause; or, matching
                             the record's packages to new_dependencies by
                             (name, manifest) as multisets, a declared
                             package the record does not list, a record
                             package the footprint does not declare
                             (unbound), a package whose status is
                             `unscreened` (its reason named) and each of a
                             package's disqualifiers (the package, version
                             and manifest named); nothing is counted, and
                             no other field of the record is ever a hit
  external-steps             external_steps is not empty
  gate-changes               gate_changes is not empty, or a declared path is
                             .mintswarm/config.yaml or a word of a
                             pipeline.gates.run command (without a leading
                             `./`, and also joined to the directory of every
                             earlier `cd ARG` in the same command, the ARG's
                             leading `./`, `.` and empty segments dropped),
                             compared case-insensitively
  tests-none                 pipeline.gates.tests is `none` and a declared
                             path is outside the `docs` component's paths
  overridden-assumptions     overridden_assumptions is not empty
  blocking-questions         for the analysis and for the plan: with a
                             usable result record (below), each of its
                             questions whose kind is `must_decide` or
                             `recommended` (the question named); with an
                             unusable one, its fixed cause; without one,
                             each such question of the document's
                             frontmatter header (below), or `no result
                             record and no frontmatter`, or `the
                             frontmatter is not usable`; prose is never
                             read; no --analysis; then, for the plan,
                             each `duplicate` or `contradicts` row of its
                             frontmatter's `related` list that no
                             `must_decide` question (from the same
                             source) names (below), as `plan: <relation>
                             <item>: no must_decide question names it`,
                             or, with a result record, `plan: the
                             frontmatter is not usable` when it opens a
                             frontmatter that does not read
  acceptance-criteria        the criteria the first cells of the plan's
                             `## Verification` table quote are not the
                             issue's `## Acceptance criteria`, compared as
                             multisets after whitespace normalisation (each
                             missing and each extra criterion named); the
                             table does not start with a header and a `---`
                             row; the issue has no criteria; no
                             --issue-document
  first-of-kind              the issue document's header (its lines before
                             the first `## ` heading) has not exactly one
                             `- **Kind:** implementation` line and one
                             `- **Components:**` line whose names, split on
                             `,` and stripped, are NAMES as a set, or a name
                             of NAMES is in the scope of no subject in the
                             history: `<type>(SCOPE)`, with an optional
                             `!`, then `: `, SCOPE split on `,` and each
                             name compared exactly; no --issue-document

A usable result record is strict JSON, an object whose `questions` is a list
of objects, each with a string `question` and a `kind` of `must_decide`,
`recommended` or `assumption`; no other field is read. A document has
frontmatter when its first line is exactly `---`; it is usable when
`mintswarm-runner tool frontmatter show` reads it as its kind's, by the one
strict schema the savers use, and whose questions are then read as a
record's. The tool is $MSW_RUST_BIN when that is set, an executable path,
and otherwise `runner-at-base.sh frontmatter` beside this directory. A
question names a related item when the item occurs in its text with no
ASCII letter, digit, `_`, `-`, `.` or `/` just before it and no ASCII
letter, digit or `_` just after it; an empty item is never named.

The limits of the limit-* rules are NAMES': per key, the largest
limits_by_component override among NAMES, and the flat limit where none
overrides; a reason names the override when it decides the limit, that of
the first of NAMES giving the value.

A usable screen record is strict JSON, an object whose `tool` is
`dependency-screen`, `version` the integer 1, `mode` `plan` and `packages` a
list of objects, each with string `name`, `manifest` and `reason`, `status`
`screened` or `unscreened`, and `disqualifiers` a list of unique values out
of `advisory`, `yanked`, `deprecated` and `typosquat`; other keys are read
by nobody here. With no new_dependencies, no --screen and a record with no
packages are both clean.

Issue criteria are the column-0 items of `## Acceptance criteria` marked
`N.`, `N)`, `-`, `*` or `+`, with an optional `[ ]` or `[x]` after the
marker; following non-blank lines that are not items belong to the item, and
so do indented lines after a blank line, its later paragraphs; a line at
column 0 after a blank line that is not an item ends it. Table rows are
split on `|` not preceded by `\\`, and `\\|` then reads as `|`. Question and
criterion text, and the screen record's text, in reasons is put on one line
and cut to 200 characters.

When `footprint` is a hit, the rules from require-human-paths to
overridden-assumptions, which read the footprint, are not evaluated; the
three document rules always are.

The verdict is .mintswarm/job/outputs/floor.json, written to a temporary
file and renamed onto it, with these keys in this order: `tool`
(`mintswarm-plan-floor`), `version` (4), `plan` ({`path`, `sha256` of its
bytes}), `issue_document`, `analysis` and `screen` (each {`path`, `sha256`
of its bytes}, or null when not given), `components` (NAMES as a list), `base` ({`ref` as
given, `commit`, the full hash}), `config` (`.mintswarm/config.yaml`),
`mode` (as read), `verdict` (`hit` or `clean`), `rules` (one {`rule`,
`result`, `reasons`} per evaluated rule, in the order above, `reasons` empty
when clean) and `not_evaluated` (the identifiers skipped, in order). One
line per evaluated rule is printed, then `floor: hit` or `floor: clean`.

Under mode `human` the floor does not run: a person decides from the
package, so the config is unusable input (`mode human: the floor does not
run`) and no verdict is written. For each of `pipeline.plan.approval.mode`
and `pipeline.landing.mode` set to `dangerously-auto`, a run that writes a
verdict prints `warning: <key> is dangerously-auto: …` to stderr, with no
script prefix, the same line the Rust tool prints,
first (mode_warnings, which decision.py uses too).

Exits 0 when clean, 1 on any hit, 2 on unusable input: bad arguments, an
unresolvable base ref, a partial clone, a failed fetch into the object store
(a forged or missing object, a shallow history), no config at the base, an
invalid config, plan mode `human`, an unreadable or non-UTF-8 plan, issue document, analysis,
screen record or result record that exists, git or yq missing or failing,
MSW_RUST_BIN set to no executable file, mintswarm-runner failing to start
(reading the history too), a stale verdict that cannot be deleted, or any
unexpected error, reported as a fixed line naming only its class. Unusable
input leaves no verdict file, unless a stale one could not be deleted. The
interpreter itself exits 1 when it crashes outside main(), for example at
import time, so exit 0 or 1 counts only together with
a verdict file whose `plan.sha256`, `base.commit` and document bindings match
the request; exit 2 never comes with a valid verdict.

Every message is the floor's own, in the wording of rules::plan_floor and
the runner's plan-floor bundle: a failure of the JSON decoder, yq, shlex,
the operating system or git is caught where it occurs and re-raised as a
fixed cause `from` it, never shown. The domain errors and the file-error
phrases come from .mintswarm/dogfood/errors.py, loaded by path. Standard
library only, apart from running git, yq and mintswarm-runner."""

import contextlib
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
import urllib.parse
from pathlib import Path


def load_errors():
    """errors.py from the directory above this script, loaded by path without writing bytecode.

    Run as a script, a failure prints a fixed line and exits 2; imported by another tool, it raises
    ImportError."""
    written = sys.dont_write_bytecode
    sys.dont_write_bytecode = True  # leave no __pycache__ next to errors.py
    try:
        path = Path(__file__).resolve().parent.parent / "errors.py"
        spec = importlib.util.spec_from_file_location("msw_dogfood_errors", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    except Exception as exc:
        if __name__ == "__main__":
            print("floor.py: cannot load errors.py", file=sys.stderr)
            sys.exit(2)
        raise ImportError("cannot load errors.py") from exc
    finally:
        sys.dont_write_bytecode = written
    return module


errors = load_errors()

VERDICT = Path(".mintswarm/job/outputs/floor.json")
CONFIG = ".mintswarm/config.yaml"
TOOL = "mintswarm-plan-floor"
VERSION = 4
DOCS = "docs"
MODES = ("human", "shadow", "judged", "dangerously-auto")
# The old mode names, refused with the name that replaced each.
RENAMED_MODES = {"always": "human", "never": "dangerously-auto"}
# Why the floor and the decision refuse plan mode `human`: under it neither runs.
HUMAN_REFUSED = "mode human: the floor does not run"
# The mode keys a `dangerously-auto` warning names, with where each sits in the config.
MODE_KEYS = (
    ("pipeline.plan.approval.mode", ("pipeline", "plan", "approval", "mode"), "assessment"),
    ("pipeline.landing.mode", ("pipeline", "landing", "mode"), "landing stage"),
)
LIMITS = ("files", "lines", "new_files")
MIN_CONFIDENCE = 90  # the default and lowest pipeline.plan.approval.min_confidence
FOOTPRINT_KEYS = (
    "files",
    "new_files",
    "estimated_lines",
    "new_dependencies",
    "external_steps",
    "gate_changes",
    "overridden_assumptions",
)
# The eight-key footprint: production_lines right after estimated_lines.
FOOTPRINT_KEYS_V2 = FOOTPRINT_KEYS[:3] + ("production_lines",) + FOOTPRINT_KEYS[3:]
# pipeline.non_production when absent: paths whose lines are not production lines.
NON_PRODUCTION = (
    "**/tests/**",
    "**/*selftest*",
    "**/test_*.py",
    "**/*_test.*",
    "**/*.test.*",
    "**/*.spec.*",
    "**/fixtures/**",
    "**/Cargo.lock",
    "**/pnpm-lock.yaml",
)
# The screen record that dependencies/screen.py writes, as the dependency-screen rule reads it.
SCREEN_TOOL = "dependency-screen"
SCREEN_VERSION = 1
SCREEN_MODE = "plan"
SCREEN_STATUSES = ("screened", "unscreened")
DISQUALIFIERS = ("advisory", "yanked", "deprecated", "typosquat")
RULES = (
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
)
FOOTPRINT_RULES = RULES[1:13]  # the rules that read the footprint, skipped after a `footprint` hit
REQUIRED = ("--plan", "--components", "--base")
OPTIONAL = ("--issue-document", "--analysis", "--screen")
ARGS = REQUIRED + OPTIONAL
USAGE = (
    "usage: floor.py --plan PATH --components NAMES --base REF "
    "[--issue-document PATH] [--analysis PATH] [--screen PATH]"
)
FENCE = re.compile(r"^[ \t]*(?:`{3,}|~{3,})json", re.IGNORECASE)
REASON_LIMIT = 200
QUESTION_KINDS = ("must_decide", "recommended", "assumption")
KIND = "- **Kind:**"
COMPONENTS = "- **Components:**"
SCOPE = re.compile(r"[A-Za-z]+\(([^()]*)\)!?: ")
ITEM = re.compile(r"(?:[0-9]+[.)]|[-*+])(?:[ \t]+|$)(.*)", re.DOTALL)
CHECKBOX = re.compile(r"\[[ x]\](?:[ \t]+|$)(.*)", re.DOTALL)
SEPARATOR_CELL = re.compile(r"[ \t]*:?-{3,}:?[ \t]*")
CELL_BAR = re.compile(r"(?<!\\)\|")
HASH = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
MAX_DEPTH = 512  # the deepest nesting of arrays and objects a footprint may have, as rules::json reads it
# Every YAML failure, whether yq rejects the config or its JSON is not strict (a duplicate key, for one): no key
# path, as rules::plan_floor words it.
NOT_YAML = f"config: {CONFIG} at the base is not valid YAML"
NOT_UTF8_CONFIG = f"config: {CONFIG} at the base is not UTF-8"
# The integers rules::json reads: those that fit in i64 or u64.
INT_RANGE = (-(2**63), 2**64 - 1)
STORE_PREFIX = "msw-floor-objects-"
# Dropped by neutral_git_env(): config and diff settings passed through the environment, and the
# repository-local variables (readiness/check.py's GIT_LOCAL_ENV), so no variable points git elsewhere.
DROPPED_ENV = (
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
)
DROPPED_ENV_PREFIXES = ("GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_")
FALSE_WORDS = ("false", "no", "off", "0")
FETCH_OPTIONS = (
    "fetch",
    "--quiet",
    "--no-tags",
    "--no-write-commit-graph",
    "--no-auto-gc",
    "--no-auto-maintenance",
)
# What serves the fetch, run by git through the shell: the transport drops repository-local variables, so
# these are set again for it, as shell assignments, which need no `env` on PATH.
UPLOAD_PACK = (
    f"GIT_GRAFT_FILE={os.devnull} GIT_NO_REPLACE_OBJECTS=1 GIT_NO_LAZY_FETCH=1 "
    "git -c core.commitGraph=false -c advice.graftFileDeprecated=false upload-pack"
)


class InputError(errors.DomainError):
    """Unusable input: exit 2, no verdict."""


class FootprintError(errors.DomainError):
    """The footprint rule is a hit."""


class DocumentError(errors.DomainError):
    """A document rule is a hit; the message is its reason."""


class ScreenError(errors.DomainError):
    """The screen record is not usable; the message is the dependency-screen rule's fixed reason."""


class RecordError(errors.DomainError):
    """A result record is not usable; the message is its fixed cause."""


class JsonError(errors.DomainError, ValueError):
    """What strict_json's own hooks reject: a duplicate key or a constant; a ValueError, as the decoder's are."""


def glob_to_regex(pattern: str) -> re.Pattern:
    out = []
    i = 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif pattern.startswith("**", i):
            out.append(".*")
            i += 2
        elif pattern[i] == "*":
            out.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(pattern[i]))
            i += 1
    return re.compile("".join(out), re.DOTALL)


def glob_ci(pattern: str) -> re.Pattern:
    return re.compile(glob_to_regex(pattern).pattern, re.DOTALL | re.IGNORECASE)


def matching(globs: list, path: str, ci: bool = False) -> list:
    compile_ = glob_ci if ci else glob_to_regex
    return [g for g in globs if compile_(g).fullmatch(path)]


# --- strict JSON ---------------------------------------------------------


def _no_duplicates(pairs: list) -> dict:
    result = {}
    for key, value in pairs:
        if key in result:
            raise JsonError(f"duplicate key {key!r}")
        result[key] = value
    return result


def _no_constant(name: str):
    raise JsonError(f"{name} is not allowed")


def strict_json(text: str):
    return json.loads(text, object_pairs_hook=_no_duplicates, parse_constant=_no_constant)


def canonical(value) -> str:
    return json.dumps(value, sort_keys=True, ensure_ascii=False)


# --- arguments -----------------------------------------------------------


def parse_args(argv: list) -> dict:
    args = {}
    i = 0
    while i < len(argv):
        name = argv[i]
        if name not in ARGS:
            raise InputError(f"unknown argument {name!r}; {USAGE}")
        if name in args:
            raise InputError(f"{name} given twice; {USAGE}")
        if i + 1 >= len(argv):
            raise InputError(f"{name} needs a value; {USAGE}")
        value = argv[i + 1]
        if value == "" or value in ARGS:
            raise InputError(f"{name} needs a value; {USAGE}")
        args[name] = value
        i += 2
    missing = [name for name in REQUIRED if name not in args]
    if missing:
        raise InputError(f"missing {', '.join(missing)}; {USAGE}")
    if args["--base"].startswith("-"):
        raise InputError(f"--base must not start with '-': {args['--base']!r}")
    return {
        "plan": args["--plan"],
        "components": args["--components"].split(","),
        "base": args["--base"],
        "issue_document": args.get("--issue-document"),
        "analysis": args.get("--analysis"),
        "screen": args.get("--screen"),
    }


# --- base-ref configuration ---------------------------------------------


def cannot_run(program: str, exc: OSError) -> InputError:
    """The unusable input for a program that does not start, named by the file-error phrase of why."""
    return InputError(f"cannot run {program}: {errors.read_phrase(exc)}")


def run(argv: list, data: bytes = None) -> bytes:
    try:
        proc = subprocess.run(argv, input=data, capture_output=True)
    except OSError as exc:
        raise cannot_run(argv[0], exc) from exc
    if proc.returncode != 0:
        raise InputError(f"{command_name(argv)} failed: exit {proc.returncode}")
    return proc.stdout


def command_name(argv: list) -> str:
    """The program and its first word after git's --git-dir and -c options, such as `git fetch`."""
    i = 1
    while i < len(argv) and argv[0] == "git" and (argv[i].startswith("--git-dir=") or argv[i] == "-c"):
        i += 1 if argv[i].startswith("--git-dir=") else 2
    return " ".join(argv[:1] + argv[i : i + 1])


def git_argv(git_dir, *args: str) -> list:
    """`git --git-dir=<git_dir> args...`, or `git args...` in the working directory when git_dir is None."""
    return ["git", f"--git-dir={git_dir}", *args] if git_dir is not None else ["git", *args]


# --- the object store ----------------------------------------------------


def neutral_git_env() -> None:
    """Keep system, global and environment config, the repository location, replace objects, grafts, the
    commit-graph and lazy fetches away from every git command this process runs."""
    for name in list(os.environ):
        if name in DROPPED_ENV or name.startswith(DROPPED_ENV_PREFIXES):
            del os.environ[name]
    os.environ.update(
        {
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_GRAFT_FILE": os.devnull,
            "GIT_ATTR_NOSYSTEM": "1",
            "GIT_NO_REPLACE_OBJECTS": "1",
            "GIT_NO_LAZY_FETCH": "1",  # git 2.45 and later; older git ignores it
            "GIT_CONFIG_COUNT": "2",
            "GIT_CONFIG_KEY_0": "core.commitGraph",
            "GIT_CONFIG_VALUE_0": "false",
            # GIT_GRAFT_FILE names an existing file, so git would print its grafts deprecation hint first
            "GIT_CONFIG_KEY_1": "advice.graftFileDeprecated",
            "GIT_CONFIG_VALUE_1": "false",
        }
    )


def check_no_promisor() -> None:
    """Refuse a partial clone: a missing object would be fetched lazily, running whatever command its config
    names. git 2.44 makes a remote a promisor through extensions.partialClone, a true remote.<name>.promisor or
    any remote.<name>.partialCloneFilter; `git config --list` gives those names in lower case."""
    found = []
    for entry in run(["git", "config", "-z", "--list"]).decode("utf-8", errors="replace").split("\0"):
        key, newline, value = entry.partition("\n")
        if key == "extensions.partialclone":
            found.append(f"extensions.partialClone {value}")
        elif (
            key.startswith("remote.")
            and key.endswith(".promisor")
            and (not newline or value.lower() not in FALSE_WORDS)
        ):
            found.append(f"{key} {value or 'true'}")
        elif key.startswith("remote.") and key.endswith(".partialclonefilter"):
            found.append(f"{key} {value}")
    if found:
        raise InputError(f"the repository is a partial clone ({', '.join(found)}): its objects are not read")


def resolve_id(label: str, ref: str) -> str:
    """The full id of the object ref names in the job repository, which must hold it; not peeled."""
    try:
        proc = subprocess.run(
            ["git", "rev-parse", "--verify", "--quiet", "--end-of-options", f"{ref}^{{object}}"], capture_output=True
        )
    except OSError as exc:
        raise cannot_run("git", exc) from exc
    oid = proc.stdout.decode("ascii", errors="replace").strip()
    if proc.returncode != 0 or not HASH.fullmatch(oid):
        raise InputError(f"{label} ref {ref!r} does not resolve to a commit")
    return oid


def exit_status(returncode: int) -> str:
    """A program's exit status in the runner's words: `exit code N`, or `no exit code` when a signal ended it."""
    return f"exit code {returncode}" if returncode >= 0 else "no exit code"


def fetch(argv: list) -> None:
    """Run one step of filling the object store; a failure is the fetch's, named by its command and exit status."""
    try:
        proc = subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except OSError as exc:
        raise cannot_run(argv[0], exc) from exc
    if proc.returncode != 0:
        raise InputError(
            "the fetch from the job repository into a fresh object store failed "
            f"({command_name(argv)}, {exit_status(proc.returncode)})"
        )


@contextlib.contextmanager
def object_store(refs: dict):
    """Yield (store, {label: commit}) for refs ({label: ref}): a fresh bare store in the system temp directory,
    filled by a by-hash fetch from the job repository that re-hashes every object, its closure from every
    fetched id then walked, and removed afterwards.

    Ref names are resolved in the job repository without peeling; the store peels each id to its commit.
    Run under neutral_git_env(); job_object_store() sees to that."""
    ids = {label: resolve_id(label, ref) for label, ref in refs.items()}
    common = run(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"]).decode("utf-8")
    common = common.rstrip("\n")
    if not common.startswith("/"):
        raise InputError(f"the job repository's git directory {common!r} is not an absolute path")
    store = tempfile.mkdtemp(prefix=STORE_PREFIX)
    try:
        run(["git", "init", "--bare", "--quiet", "--template=", store])
        wanted = sorted(set(ids.values()))
        fetch(
            git_argv(
                store,
                "-c",
                "protocol.version=2",
                *FETCH_OPTIONS,
                f"--upload-pack={UPLOAD_PACK}",
                "file://" + urllib.parse.quote(common),
                *wanted,
            )
        )
        shallow = run(git_argv(store, "rev-parse", "--is-shallow-repository")).decode("ascii").strip()
        if shallow != "false":
            raise InputError("the fetch from the job repository gave a shallow history")
        # A .git/shallow in the job repository cuts what upload-pack sends without marking the store shallow,
        # so the store's closure from every fetched id is walked: a missing object fails the fetch.
        fetch(git_argv(store, "rev-list", "--objects", *wanted, "--"))
        commits = {}
        for label, oid in ids.items():
            try:
                commits[label] = resolve_base(oid, git_dir=store)
            except InputError as error:
                raise InputError(f"{label} ref {refs[label]!r} does not resolve to a commit") from error
        yield store, commits
    finally:
        shutil.rmtree(store, ignore_errors=True)


@contextlib.contextmanager
def job_object_store(refs: dict):
    """object_store(refs) under the neutral git environment, a partial clone refused before any fetch."""
    neutral_git_env()
    check_no_promisor()
    with object_store(refs) as result:
        yield result


def resolve_base(ref: str, git_dir=None) -> str:
    try:
        proc = subprocess.run(
            git_argv(git_dir, "rev-parse", "--verify", "--quiet", "--end-of-options", f"{ref}^{{commit}}"),
            capture_output=True,
        )
    except OSError as exc:
        raise cannot_run("git", exc) from exc
    commit = proc.stdout.decode("ascii", errors="replace").strip()
    if proc.returncode != 0 or not HASH.fullmatch(commit):
        raise InputError(f"base ref {ref!r} does not resolve to a commit")
    return commit


def load_config(commit: str, git_dir=None) -> dict:
    try:
        proc = subprocess.run(git_argv(git_dir, "show", f"{commit}:{CONFIG}"), capture_output=True)
    except OSError as exc:
        raise cannot_run("git", exc) from exc
    if proc.returncode != 0:
        raise InputError(f"no {CONFIG} at {commit}")
    try:
        proc.stdout.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise InputError(NOT_UTF8_CONFIG) from exc
    try:
        converted = subprocess.run(["yq", "-p=yaml", "-o=json", "."], input=proc.stdout, capture_output=True)
    except OSError as exc:
        raise cannot_run("yq", exc) from exc
    if converted.returncode != 0:
        raise InputError(NOT_YAML)
    try:
        config = strict_json(converted.stdout.decode("utf-8"))
    except (UnicodeDecodeError, ValueError, RecursionError) as exc:
        raise InputError(NOT_YAML) from exc
    if not isinstance(config, dict):
        raise InputError(f"{CONFIG} at {commit} is not a mapping")
    return config


def string_list(value, where: str, optional: bool = True) -> list:
    if value is None and optional:
        return []
    if not isinstance(value, list) or not all(isinstance(v, str) for v in value):
        raise InputError(f"config: {where} must be a list of strings")
    return value


def validate_config(config: dict, names: list) -> dict:
    components = config.get("components")
    if not isinstance(components, dict):
        raise InputError("config: components must be a mapping")
    paths = {}
    for name, spec in components.items():
        if not isinstance(spec, dict):
            raise InputError(f"config: components.{name} must be a mapping")
        paths[name] = string_list(spec.get("paths"), f"components.{name}.paths")
    shared = string_list(config.get("shared"), "shared")

    pipeline = config.get("pipeline")
    if not isinstance(pipeline, dict):
        raise InputError("config: pipeline.plan.approval is missing")
    plan = pipeline.get("plan")
    if plan is None:
        plan = {}
    if not isinstance(plan, dict):
        raise InputError("config: pipeline.plan must be a mapping")
    if "approval" not in plan:
        raise InputError("config: pipeline.plan.approval is missing")
    approval = plan["approval"]
    if not isinstance(approval, dict):
        raise InputError("config: pipeline.plan.approval must be a mapping")
    unknown = sorted(set(approval) - {"mode", "require_human", "limits", "min_confidence", "limits_by_component"})
    if unknown:
        raise InputError(f"config: unknown keys in pipeline.plan.approval: {', '.join(unknown)}")
    mode = approval.get("mode")
    if mode not in MODES:
        renamed = f"; {mode} is now {RENAMED_MODES[mode]}" if mode in RENAMED_MODES else ""
        raise InputError(
            f"config: pipeline.plan.approval.mode must be one of {', '.join(MODES)}, not {mode!r}{renamed}"
        )

    min_confidence = approval.get("min_confidence", MIN_CONFIDENCE)
    if (
        not isinstance(min_confidence, int)
        or isinstance(min_confidence, bool)
        or not MIN_CONFIDENCE <= min_confidence <= 100
    ):
        raise InputError(
            f"config: pipeline.plan.approval.min_confidence must be an integer from {MIN_CONFIDENCE} to 100, "
            f"not {min_confidence!r}"
        )

    require = approval.get("require_human")
    if require is None:
        require = {}
    if not isinstance(require, dict):
        raise InputError("config: pipeline.plan.approval.require_human must be a mapping")
    unknown = sorted(set(require) - {"components", "paths"})
    if unknown:
        raise InputError(f"config: unknown keys in require_human: {', '.join(unknown)}")
    rh_components = string_list(require.get("components"), "require_human.components")
    rh_paths = string_list(require.get("paths"), "require_human.paths")
    undefined = [c for c in rh_components if c not in components]
    if undefined:
        raise InputError(f"config: require_human.components names undefined components: {', '.join(undefined)}")

    limits = approval.get("limits")
    if not isinstance(limits, dict) or set(limits) != set(LIMITS):
        raise InputError(f"config: pipeline.plan.approval.limits must have exactly {', '.join(LIMITS)}")
    for key in LIMITS:
        value = limits[key]
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            raise InputError(f"config: limits.{key} must be a non-negative integer, not {value!r}")

    non_production = pipeline.get("non_production", list(NON_PRODUCTION))
    string_list(non_production, "pipeline.non_production", optional=False)

    by_component = approval.get("limits_by_component", {})
    if not isinstance(by_component, dict):
        raise InputError("config: pipeline.plan.approval.limits_by_component must be a mapping")
    for name, overrides in by_component.items():
        where = f"pipeline.plan.approval.limits_by_component.{name}"
        if name not in components:
            raise InputError(f"config: {where} names an undefined component")
        if not isinstance(overrides, dict):
            raise InputError(f"config: {where} must be a mapping")
        unknown = sorted(set(overrides) - set(LIMITS))
        if unknown:
            raise InputError(f"config: unknown keys in {where}: {', '.join(map(str, unknown))}")
        for key, value in overrides.items():
            if not isinstance(value, int) or isinstance(value, bool) or value < 0:
                raise InputError(f"config: {where}.{key} must be a non-negative integer, not {value!r}")

    gates = pipeline.get("gates")
    if gates is None:
        gates = {}
    if not isinstance(gates, dict):
        raise InputError("config: pipeline.gates must be a mapping")
    tests = gates.get("tests")
    if tests is not None and not isinstance(tests, str):
        raise InputError("config: pipeline.gates.tests must be a string")
    run_ = gates.get("run")
    if run_ is None:
        run_ = []
    if not isinstance(run_, list):
        raise InputError("config: pipeline.gates.run must be a list")
    gate_words = []
    for index, gate in enumerate(run_):
        if not isinstance(gate, dict) or not isinstance(gate.get("command"), str):
            raise InputError(f"config: pipeline.gates.run[{index}] must be a mapping with a command string")
        name = gate.get("name") if isinstance(gate.get("name"), str) else f"pipeline.gates.run[{index}]"
        words = split_command(gate["command"], index)
        directory = []
        for index, word in enumerate(words):
            while word.startswith("./"):
                word = word[2:]
            gate_words.append((name, word))
            if directory:
                gate_words.append((name, "/".join([*directory, word])))
            if index > 0 and words[index - 1] == "cd":
                directory += [segment for segment in word.split("/") if segment not in ("", ".")]

    if "" in names:
        raise InputError("--components has an empty name")
    for index, name in enumerate(names):
        if name in names[:index]:
            raise InputError(f"--components names {name!r} twice")
    for name in names:
        if name not in components:
            raise InputError(f"--components {name!r} is not a component in the config")
    chosen = {}
    sources = {}
    for key in LIMITS:
        for name in names:
            value = by_component.get(name, {}).get(key)
            if value is not None and (key not in chosen or value > chosen[key]):
                chosen[key] = value
                sources[key] = f"limits_by_component.{name}"
    return {
        "paths": paths,
        "shared": shared,
        "mode": mode,
        "min_confidence": min_confidence,
        "rh_components": rh_components,
        "rh_paths": rh_paths,
        "limits": {key: chosen.get(key, limits[key]) for key in LIMITS},
        "limit_sources": sources,
        "non_production": list(non_production),
        "tests": tests,
        "gate_words": gate_words,
    }


def mode_warnings(config: dict) -> list:
    """A warning for each of pipeline.plan.approval.mode and pipeline.landing.mode set to dangerously-auto, in
    that order: the wording of mintswarm_config's RepoConfig::warnings."""
    warnings = []
    for key, path, skipped in MODE_KEYS:
        value = config
        for part in path:
            value = value.get(part) if isinstance(value, dict) else None
        if value == "dangerously-auto":
            warnings.append(
                f"{key} is dangerously-auto: no {skipped} runs, and a clean floor approves without a person"
            )
    return warnings


def split_command(command: str, index: int) -> list:
    """The words of pipeline.gates.run[index]'s command, split as shlex.split splits it; why it does not split is read
    from the lexer's state, never from the error's text."""
    lex = shlex.shlex(command, posix=True)
    lex.whitespace_split = True
    lex.commenters = ""
    try:
        return list(lex)
    except ValueError as exc:
        why = "a backslash ends the command" if lex.state in lex.escape else "a quote is not closed"
        raise InputError(f"config: pipeline.gates.run[{index}].command: does not split: {why}") from exc


def prepare(commit: str, components: list, plan: bytes, git_dir=None) -> tuple:
    """(config, cfg): the config at commit, validated for components. The plan is not read here."""
    config = load_config(commit, git_dir=git_dir)
    return config, validate_config(config, components)


# --- footprint -----------------------------------------------------------


def read_failure(what: str, path, exc: BaseException) -> InputError:
    """The unusable input for a file that cannot be read: where its bytes stop being UTF-8, or the phrase for its
    OSError."""
    if isinstance(exc, UnicodeDecodeError):
        why = f"it is not UTF-8 at byte {exc.start}"
    else:
        why = errors.read_phrase(exc)
    return InputError(f"cannot read the {what} {path}: {why}")


def read_plan(path: str) -> bytes:
    return read_document(path, "plan")


def is_heading(line: str) -> bool:
    return line.startswith("## ")


def locate_footprint(lines: list) -> str:
    sections = [i for i, line in enumerate(lines) if line == "## Footprint"]
    if not sections:
        raise FootprintError("no '## Footprint' section")
    if len(sections) > 1:
        raise FootprintError(f"{len(sections)} '## Footprint' sections")
    section = sections[0]
    before = [lines[i] for i in range(section) if is_heading(lines[i])]
    if not before or before[-1] != "## Steps":
        found = repr(before[-1]) if before else "nothing"
        raise FootprintError(f"'## Footprint' must follow '## Steps', it follows {found}")
    fences = [i for i, line in enumerate(lines) if FENCE.match(line)]
    if len(fences) != 1:
        raise FootprintError(f"{len(fences)} json fences in the plan, expected 1")
    start = fences[0]
    if lines[start] != "```json":
        raise FootprintError(f"line {start + 1}: the json fence must be exactly '```json'")
    previous = next((lines[i] for i in range(start - 1, -1, -1) if lines[i].strip()), None)
    if previous != "## Footprint":
        raise FootprintError("the json fence must come right after '## Footprint'")
    end = next((i for i in range(start + 1, len(lines)) if lines[i] == "```"), None)
    if end is None:
        raise FootprintError("the json fence is not closed")
    for i in range(end + 1, len(lines)):
        if is_heading(lines[i]):
            break
        if lines[i].strip():
            raise FootprintError(f"line {i + 1}: text after the footprint block")
    return "\n".join(lines[start + 1 : end])


def check_path(path: str, where: str) -> None:
    def bad(why: str):
        raise FootprintError(f"{where}: {path!r} {why}")

    if path == "":
        bad("is empty")
    if any(unicodedata.category(c) == "Cc" for c in path):
        bad("has a control character")
    for c in "\\*?[]":
        if c in path:
            bad(f"has {c!r}")
    if path.startswith("/"):
        bad("is absolute")
    if path.startswith("./"):
        bad("starts with './'")
    if path.endswith("/"):
        bad("ends with '/'")
    if any(segment in ("", ".", "..") for segment in path.split("/")):
        bad("has an empty, '.' or '..' segment")
    lower = path.lower()
    if lower == ".mintswarm/job" or lower.startswith(".mintswarm/job/"):
        bad("is under .mintswarm/job/")


def check_list(value, key: str) -> list:
    if not isinstance(value, list):
        raise FootprintError(f"{key} must be a list")
    seen = set()
    for item in value:
        if item is None:
            raise FootprintError(f"{key} holds null")
        form = canonical(item)
        if form in seen:
            raise FootprintError(f"{key} holds {form} twice")
        seen.add(form)
    return value


def check_entries(value: list, key: str, fields: tuple) -> None:
    for item in value:
        if not isinstance(item, dict) or set(item) != set(fields) or len(item) != len(fields):
            raise FootprintError(f"each {key} entry must have exactly {', '.join(fields)}")
        for field in fields:
            if not isinstance(item[field], str):
                raise FootprintError(f"{key}.{field} must be a string")


def too_deep(text: str):
    """The offset of the first `[` or `{` outside strings nested deeper than MAX_DEPTH, where rules::json stops if
    nothing before it is wrong, or None when there is none."""
    depth = 0
    in_string = False
    i = 0
    while i < len(text):
        c = text[i]
        if in_string:
            if c == "\\":
                i += 1
            elif c == '"':
                in_string = False
        elif c == '"':
            in_string = True
        elif c in "[{":
            depth += 1
            if depth > MAX_DEPTH:
                return i
        elif c in "]}":
            depth -= 1
        i += 1
    return None


def decode_failure(exc: json.JSONDecodeError) -> str:
    """Where decoding stopped, as rules::json reports it: at a closing `]` or `}` right after a comma, the comma,
    as Python 3.13 and later report it."""
    pos = exc.pos
    if exc.doc[pos : pos + 1] in ("]", "}"):
        before = exc.doc[:pos].rstrip(" \t\n\r")
        if before.endswith(","):
            pos = len(before) - 1
    line, column = errors.text_position(exc.doc, pos)
    return f"not valid JSON: line {line} column {column}"


def _bounded_int(digits: str) -> int:
    """An integer of the footprint, which rules::json reads only in i64 or u64; checked before int(), so no digit
    limit of Python's is ever reached."""
    if len(digits.lstrip("-")) <= 20:
        value = int(digits)
        if INT_RANGE[0] <= value <= INT_RANGE[1]:
            return value
    raise JsonError("an integer is out of range")


def strict_footprint(text: str):
    """text read as strict JSON with the footprint's hooks: no duplicate key, constant or integer outside i64 and
    u64."""
    return json.loads(text, object_pairs_hook=_no_duplicates, parse_constant=_no_constant, parse_int=_bounded_int)


def footprint_json(block: str):
    """The footprint block read as strict JSON; a FootprintError with a fixed cause when it is not.

    The first error in the text is the one reported, as rules::json reads it in one pass. Past a container nested
    deeper than MAX_DEPTH, only the text before it is decoded: an error of the decoder or a hook there comes first;
    an error at the cut, where the deep container stands as a value, is the depth error; and a cut where no value
    may stand, or after a whole document, is a syntax error there, as rules::json reports it."""
    prefix = "the footprint is not strict JSON: "
    deep = too_deep(block)
    try:
        if deep is None:
            return strict_footprint(block)
        strict_footprint(block[:deep])
    except JsonError as error:
        raise FootprintError(prefix + str(error)) from error
    except json.JSONDecodeError as exc:
        if deep is None or exc.pos < deep:
            raise FootprintError(prefix + decode_failure(exc)) from exc
        # At the cut: the deep container is the error when a value may stand there, as with `[]` in its place,
        # which no token before the cut can run on into, as a number would run on into `0`.
        try:
            strict_footprint(block[:deep] + "[]")
        except json.JSONDecodeError as cut:
            if cut.pos > deep:
                line, column = errors.text_position(block, deep)
                raise FootprintError(prefix + f"nested deeper than {MAX_DEPTH}: line {line} column {column}") from exc
        except JsonError:
            pass
    line, column = errors.text_position(block, deep)
    raise FootprintError(prefix + f"not valid JSON: line {line} column {column}")


def parse_footprint(text: str) -> dict:
    lines = [line[:-1] if line.endswith("\r") else line for line in text.split("\n")]
    block = locate_footprint(lines)
    document = footprint_json(block)
    if not isinstance(document, dict) or list(document) != ["footprint"]:
        raise FootprintError("the top level must be an object with the single key 'footprint'")
    footprint = document["footprint"]
    if not isinstance(footprint, dict):
        raise FootprintError("footprint must be an object")
    if tuple(footprint) not in (FOOTPRINT_KEYS, FOOTPRINT_KEYS_V2):
        raise FootprintError(
            f"footprint keys must be exactly {', '.join(FOOTPRINT_KEYS)}, in that order, "
            "optionally with production_lines right after estimated_lines"
        )
    lines_ = footprint["estimated_lines"]
    if not isinstance(lines_, int) or isinstance(lines_, bool) or lines_ < 0:
        raise FootprintError(f"estimated_lines must be an integer of 0 or more, not {lines_!r}")
    production = footprint.get("production_lines", lines_)
    if not isinstance(production, int) or isinstance(production, bool) or not 0 <= production <= lines_:
        raise FootprintError(f"production_lines must be an integer from 0 to estimated_lines, not {production!r}")
    for key in FOOTPRINT_KEYS:
        if key != "estimated_lines":
            check_list(footprint[key], key)
    for key in ("files", "new_files", "external_steps", "gate_changes"):
        if not all(isinstance(item, str) for item in footprint[key]):
            raise FootprintError(f"{key} must hold strings")
    check_entries(footprint["new_dependencies"], "new_dependencies", ("name", "manifest"))
    check_entries(footprint["overridden_assumptions"], "overridden_assumptions", ("assumption", "reason"))
    if not footprint["files"]:
        raise FootprintError("files is empty: a plan changes at least one file")
    for path in footprint["new_files"]:
        if path not in footprint["files"]:
            raise FootprintError(f"new_files: {path!r} is not in files")
    for path in footprint["files"]:
        check_path(path, "files")
    for path in footprint["new_files"]:
        check_path(path, "new_files")
    for dep in footprint["new_dependencies"]:
        check_path(dep["manifest"], "new_dependencies.manifest")
    if "production_lines" not in footprint:  # a seven-key footprint: every line is a production line
        footprint = {key: production if key == "production_lines" else footprint[key] for key in FOOTPRINT_KEYS_V2}
    return footprint


# --- rules ---------------------------------------------------------------


def parse_screen(text: str) -> dict:
    """The screen record in text; raises ScreenError with a fixed cause when it is not one this rule reads."""
    try:
        record = strict_json(text)
    except (ValueError, RecursionError) as exc:
        raise ScreenError("the screen record is not strict JSON") from exc
    if not isinstance(record, dict):
        raise ScreenError("the screen record is not a JSON object")
    if record.get("tool") != SCREEN_TOOL:
        raise ScreenError(f"the screen record's tool is not {SCREEN_TOOL}")
    if type(record.get("version")) is not int or record["version"] != SCREEN_VERSION:
        raise ScreenError(f"the screen record's version is not {SCREEN_VERSION}")
    if record.get("mode") != SCREEN_MODE:
        raise ScreenError(f"the screen record's mode is not {SCREEN_MODE}")
    packages = record.get("packages")
    if not isinstance(packages, list):
        raise ScreenError("the screen record's packages is not a list")
    for package in packages:
        if not isinstance(package, dict) or not all(
            isinstance(package.get(key), str) for key in ("name", "manifest", "reason")
        ):
            raise ScreenError("a package of the screen record has no string name, manifest or reason")
        if package.get("status") not in SCREEN_STATUSES:
            raise ScreenError("a package of the screen record has a status other than screened or unscreened")
        found = package.get("disqualifiers")
        if (
            not isinstance(found, list)
            or not all(isinstance(item, str) and item in DISQUALIFIERS for item in found)
            or len(set(found)) != len(found)
        ):
            raise ScreenError(
                "a package of the screen record has disqualifiers that are not unique values of "
                + ", ".join(DISQUALIFIERS)
            )
    return record


def screen_reasons(footprint: dict, text) -> list:
    """The dependency-screen rule's reasons; text is the screen record's, or None when none is given."""
    declared = [(dep["name"], dep["manifest"]) for dep in footprint["new_dependencies"]]
    if text is None:
        if not declared:
            return []
        count = len(declared)
        return [f"{count} declared package{'' if count == 1 else 's'} and no screen record (--screen)"]
    try:
        record = parse_screen(text)
    except ScreenError as error:
        return [str(error)]
    reasons = []
    remaining = list(declared)
    for package in record["packages"]:
        pair = (package["name"], package["manifest"])
        label = f"{flat(package['name'])} ({flat(package['manifest'])})"
        if pair not in remaining:
            reasons.append(f"the screen record lists {label}, which the footprint does not declare: unbound")
            continue
        remaining.remove(pair)
        if package["status"] == "unscreened":
            reasons.append(f"{label} is unscreened: {flat(package['reason']) or 'no reason given'}")
        version = package.get("version")
        version = flat(version) if isinstance(version, str) else "of an unknown version"
        for disqualifier in package["disqualifiers"]:
            reasons.append(
                f"{flat(package['name'])} {version} ({flat(package['manifest'])}) is disqualified: {disqualifier}"
            )
    for name, manifest in remaining:
        reasons.append(
            f"{flat(name)} ({flat(manifest)}) is declared but not screened: the screen record does not list it"
        )
    return reasons


def evaluate(footprint: dict, components: list, cfg: dict, screen=None) -> list:
    declared = list(footprint["files"])
    for dep in footprint["new_dependencies"]:
        if dep["manifest"] not in declared:
            declared.append(dep["manifest"])
    paths = cfg["paths"]
    shared = cfg["shared"]
    results = []

    def rule(name: str, reasons: list) -> None:
        results.append({"rule": name, "result": "hit" if reasons else "clean", "reasons": reasons})

    reasons = []
    for path in declared:
        for glob in matching(cfg["rh_paths"], path, ci=True):
            reasons.append(f"{path} matches require_human.paths {glob}")
    rule("require-human-paths", reasons)

    reasons = []
    for component in components:
        if component in cfg["rh_components"]:
            reasons.append(f"the issue's component {component} is in require_human.components")
    for path in declared:
        for name in cfg["rh_components"]:
            for glob in matching(paths[name], path, ci=True):
                reasons.append(f"{path} is in component {name} ({glob}), which requires a human")
    rule("require-human-components", reasons)

    if len(components) == 1:
        outside = f"component {components[0]}"
    else:
        outside = f"components {', '.join(components)}"
    reasons = []
    for path in declared:
        if not any(matching(paths[c], path) for c in components) and not matching(shared, path):
            reasons.append(f"{path} is outside {outside} and shared")
    rule("component-scope", reasons)

    reasons = []
    for path in declared:
        if not matching(shared, path) and not any(matching(globs, path) for globs in paths.values()):
            reasons.append(f"{path} is in no component and not in shared")
    rule("no-component", reasons)

    limits = cfg["limits"]
    sources = cfg.get("limit_sources", {})
    split = any(matching(cfg["non_production"], path) for path in footprint["files"])
    production = footprint["production_lines"]
    lines = ("production_lines" if split or production < footprint["estimated_lines"] else "lines", production)
    for name, key, label, value in (
        ("limit-files", "files", "files", len(footprint["files"])),
        ("limit-lines", "lines", lines[0], lines[1]),
        ("limit-new-files", "new_files", "new_files", len(footprint["new_files"])),
    ):
        source = f" ({sources[key]})" if key in sources else ""
        over = value > limits[key]
        rule(name, [f"{label} is {value}, over the limit of {limits[key]}{source}"] if over else [])

    rule("dependency-screen", screen_reasons(footprint, screen))

    rule("external-steps", [f"external step: {step}" for step in footprint["external_steps"]])

    reasons = [f"declared gate change: {change}" for change in footprint["gate_changes"]]
    for path in declared:
        if path.lower() == CONFIG.lower():
            reasons.append(f"{path} holds the gate definitions (pipeline.gates.run)")
        for name, word in cfg["gate_words"]:
            if path.lower() == word.lower():
                reasons.append(f"{path} is named by gate {name}")
    rule("gate-changes", reasons)

    reasons = []
    if cfg["tests"] == "none":
        docs = paths.get(DOCS, [])
        for path in declared:
            if not matching(docs, path):
                reasons.append(f"pipeline.gates.tests is none and {path} is outside component {DOCS}")
    rule("tests-none", reasons)

    rule(
        "overridden-assumptions",
        [
            f"overridden assumption: {item['assumption']} ({item['reason']})"
            for item in footprint["overridden_assumptions"]
        ],
    )
    return results


# --- documents -----------------------------------------------------------


def read_document(path: str, what: str) -> bytes:
    try:
        data = Path(path).read_bytes()
        data.decode("utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise read_failure(what, path, exc) from exc
    return data


def document_lines(text: str) -> list:
    return [line[:-1] if line.endswith("\r") else line for line in text.split("\n")]


def headings(lines: list) -> list:
    """(index, level) of each `# ` (1) and `## ` (2) heading outside fenced blocks."""
    found = []
    fence = None  # (character, length) of the open fence
    for i, line in enumerate(lines):
        stripped = line.lstrip(" \t")
        run = re.match(r"`{3,}|~{3,}", stripped)
        if fence is not None:
            if (
                run
                and run.group()[0] == fence[0]
                and len(run.group()) >= fence[1]
                and not stripped[len(run.group()) :].strip()
            ):
                fence = None
            continue
        if run:
            fence = (run.group()[0], len(run.group()))
        elif line.startswith("## "):
            found.append((i, 2))
        elif line.startswith("# "):
            found.append((i, 1))
    return found


def section(lines: list, title: str, what: str, ends: tuple = (1, 2)) -> tuple:
    """(index of the first body line, body lines) of the one `## <title>` section; raises DocumentError.

    The section runs to the next heading of a level in ends."""
    marks = headings(lines)
    starts = [i for i, level in marks if level == 2 and lines[i].rstrip() == f"## {title}"]
    if not starts:
        raise DocumentError(f"{what}: no '## {title}' section")
    if len(starts) > 1:
        raise DocumentError(f"{what}: {len(starts)} '## {title}' sections")
    start = starts[0]
    end = next((i for i, level in marks if i > start and level in ends), len(lines))
    return start + 1, lines[start + 1 : end]


def issue_body(text: str) -> list:
    """The issue document's lines before its first `## Comments` heading."""
    lines = document_lines(text)
    comments = [i for i, level in headings(lines) if level == 2 and lines[i].rstrip() == "## Comments"]
    return lines[: comments[0]] if comments else lines


def flat(text: str) -> str:
    """Document text on one line, cut to REASON_LIMIT characters."""
    return " ".join(text.split())[:REASON_LIMIT]


def record_path(path: str) -> Path:
    """The result record beside a document, named as save-output.py names it: `.md` replaced by `.result.json`."""
    document = Path(path)
    stem = document.name[:-3] if document.name.endswith(".md") else document.name
    return document.with_name(stem + ".result.json")


def read_record(path: str):
    """The bytes of the result record beside the document at path, or None when there is none."""
    record = record_path(path)
    try:
        data = record.read_bytes()
        data.decode("utf-8")
    except FileNotFoundError:
        return None
    except (OSError, UnicodeDecodeError) as exc:
        raise read_failure("result record", record, exc) from exc
    return data


def record_questions(text: str) -> list:
    """The (kind, question) pairs of a result record; raises RecordError with a fixed cause when it is not usable."""
    try:
        record = strict_json(text)
    except (ValueError, RecursionError) as exc:
        raise RecordError("it is not strict JSON") from exc
    if not isinstance(record, dict):
        raise RecordError("it is not a JSON object")
    questions = record.get("questions")
    if not isinstance(questions, list):
        raise RecordError("its questions is not a list")
    pairs = []
    for question in questions:
        if not isinstance(question, dict):
            raise RecordError("a question is not a JSON object")
        if question.get("kind") not in QUESTION_KINDS:
            raise RecordError("a question's kind is not must_decide, recommended or assumption")
        if not isinstance(question.get("question"), str):
            raise RecordError("a question's question is not a string")
        pairs.append((question["kind"], question["question"]))
    return pairs


def frontmatter_command(path: str) -> list:
    """The command that shows the frontmatter of the document at path: $MSW_RUST_BIN tool frontmatter show, or
    runner-at-base.sh beside the dogfood directory when MSW_RUST_BIN is unset."""
    binary = os.environ.get("MSW_RUST_BIN", "")
    if binary:
        if not (os.path.isfile(binary) and os.access(binary, os.X_OK)):
            raise InputError(f"MSW_RUST_BIN is not an executable file: {binary}")
        return [binary, "tool", "frontmatter", "show", path]
    here = Path(__file__).resolve().parent.parent
    return ["bash", str(here / "runner-at-base.sh"), "frontmatter", "show", path]


def frontmatter_shown(text: str) -> dict:
    """A document's frontmatter as `tool frontmatter show` prints it; raises RecordError when the tool refuses it."""
    with tempfile.TemporaryDirectory(prefix="msw-floor-frontmatter-") as tmp:
        path = os.path.join(tmp, "document.md")
        with open(path, "w", encoding="utf-8", newline="") as handle:
            handle.write(text)
        try:
            shown = subprocess.run(frontmatter_command(path), capture_output=True)
        except OSError as exc:
            raise cannot_run("mintswarm-runner", exc) from exc
    if shown.returncode != 0:
        raise RecordError("the frontmatter is not usable")
    try:
        frontmatter = strict_json(shown.stdout.decode("utf-8"))
    except (UnicodeDecodeError, ValueError, RecursionError) as exc:
        raise RecordError("the frontmatter is not usable") from exc
    if not isinstance(frontmatter, dict):
        raise RecordError("the frontmatter is not usable")
    return frontmatter


def frontmatter_questions(frontmatter: dict) -> list:
    """The (kind, question) pairs of a frontmatter `tool frontmatter show` printed; raises RecordError with a
    fixed cause when they are not usable."""
    questions = frontmatter.get("questions")
    return record_questions(json.dumps({"questions": [] if questions is None else questions}))


def has_frontmatter(text: str) -> bool:
    """Whether the document opens a frontmatter block: its first line is exactly `---`."""
    return text.split("\n", 1)[0] == "---"


# The frontmatter argument of question_reasons when the caller has not read it.
UNREAD = object()


def read_frontmatter(text: str):
    """What frontmatter_shown gives for a document that opens a frontmatter block, or None when it has none or
    the tool refuses it."""
    if not has_frontmatter(text):
        return None
    try:
        return frontmatter_shown(text)
    except RecordError:
        return None


def question_reasons(text: str, what: str, record=None, frontmatter=UNREAD) -> list:
    """The blocking-questions reasons of one document; record is the text of its result record, or None, and
    frontmatter what read_frontmatter gave for it, when the caller read it already.

    The questions come from the record when there is one, and otherwise from the document's frontmatter
    header; prose is never read. Each must_decide or recommended question is one reason."""
    if record is not None:
        try:
            questions = record_questions(record)
        except RecordError as error:
            return [f"{what}: the result record is not usable: {error}"]
    else:
        try:
            if not has_frontmatter(text):
                return [f"{what}: no result record and no frontmatter"]
            if frontmatter is UNREAD:
                frontmatter = frontmatter_shown(text)
            if frontmatter is None:
                raise RecordError("the frontmatter is not usable")
            questions = frontmatter_questions(frontmatter)
        except RecordError:
            return [f"{what}: the frontmatter is not usable"]
    return [
        f"{what}: blocking question ({kind}): {flat(question)}" for kind, question in questions if kind != "assumption"
    ]


# A question names a related item where the item stands on its own: no ASCII letter, digit, `_`, `-`, `.` or
# `/` just before it and no ASCII letter, digit or `_` just after it, as crates/rules/src/related.rs matches.
STOP_RELATIONS = ("duplicate", "contradicts")


def names_item(question: str, item: str) -> bool:
    """Whether question names item: #12 is named by `(#12)`, never by `#123`, `#12x` or `owner/repo#12`."""
    if not item:
        return False
    return re.search(r"(?<![A-Za-z0-9_./-])" + re.escape(item) + r"(?![A-Za-z0-9_])", question) is not None


def related_reasons(rows: list, must_decide: list) -> list:
    """The findings of a related list against the texts of the must_decide questions: one per duplicate or
    contradicts row that no question names, `<relation> <item>: no must_decide question names it`."""
    return [
        f"{row['relation']} {flat(row['item'])}: no must_decide question names it"
        for row in rows
        if row["relation"] in STOP_RELATIONS and not any(names_item(question, row["item"]) for question in must_decide)
    ]


def plan_related_reasons(text: str, record=None, frontmatter=None) -> list:
    """The plan's related reasons under blocking-questions; frontmatter is what read_frontmatter gave for it.

    The related list comes only from the plan's own frontmatter; a plan without one has none. The
    must_decide questions come from the record when there is one, and otherwise from the frontmatter. With
    a record, a frontmatter that does not read is `plan: the frontmatter is not usable`; without one,
    question_reasons already says so."""
    if not has_frontmatter(text):
        return []
    if frontmatter is None:
        return [] if record is None else ["plan: the frontmatter is not usable"]
    rows = frontmatter.get("related")
    try:
        questions = record_questions(record) if record is not None else frontmatter_questions(frontmatter)
    except RecordError:
        questions = []
    must_decide = [question for kind, question in questions if kind == "must_decide"]
    return [f"plan: {reason}" for reason in related_reasons(rows or [], must_decide)]


def issue_criteria(text: str) -> list:
    _, body = section(issue_body(text), "Acceptance criteria", "the issue document")
    criteria = []
    current = None
    gap = False  # a blank line since the item's last line
    for line in body:
        if not line.strip():
            gap = True
            continue
        item = ITEM.fullmatch(line)
        if item:
            rest = item.group(1)
            box = CHECKBOX.fullmatch(rest)
            current = [box.group(1) if box else rest]
            criteria.append(current)
        elif current is not None and (not gap or line[0] in " \t"):
            current.append(line)  # a wrapped line, or an indented later paragraph of the item
        else:
            current = None  # prose at column 0 after a blank line ends the item
        gap = False
    return [" ".join(" ".join(parts).split()) for parts in criteria]


def table_cells(line: str) -> list:
    row = line.strip()
    if row.startswith("|"):
        row = row[1:]
    if row.endswith("|") and not row.endswith("\\|"):
        row = row[:-1]
    return [cell.replace("\\|", "|") for cell in CELL_BAR.split(row)]


def plan_criteria(text: str) -> list:
    _, body = section(document_lines(text), "Verification", "the plan")
    rows = []
    for offset, line in enumerate(body):
        if line.strip():
            rows = body[offset:]
            break
    table = []
    for line in rows:
        if not line.lstrip(" \t").startswith("|"):
            break
        table.append(line)
    if len(table) < 2 or not all(SEPARATOR_CELL.fullmatch(cell) for cell in table_cells(table[1])):
        raise DocumentError("the plan: '## Verification' does not start with a table header and a '---' row")
    return [" ".join(table_cells(line)[0].split()) for line in table[2:]]


def criteria_reasons(issue: str, plan_text: str) -> list:
    try:
        wanted = issue_criteria(issue)
        if not wanted:
            raise DocumentError("the issue document: '## Acceptance criteria' holds no criteria")
        quoted = plan_criteria(plan_text)
    except DocumentError as error:
        return [str(error)]
    reasons = []
    remaining = list(quoted)
    for criterion in wanted:
        if criterion in remaining:
            remaining.remove(criterion)
        else:
            reasons.append(f"the Verification table lacks the criterion: {flat(criterion)}")
    extra = list(wanted)
    for row in quoted:
        if row in extra:
            extra.remove(row)
        else:
            reasons.append(f"the Verification table has a row that is not a criterion of the issue: {flat(row)}")
    return reasons


def header_value(header: list, marker: str) -> tuple:
    """(value, reason): the value of the one header line starting with marker, or why there is none."""
    found = [line for line in header if line.startswith(marker)]
    if len(found) != 1:
        return None, f"the issue document's header has {len(found)} '{marker}' lines, expected 1"
    return found[0][len(marker) :].strip(), None


def first_of_kind_reasons(issue: str, components: list, subjects: list) -> list:
    lines = issue_body(issue)
    first = next((i for i, level in headings(lines) if level == 2), len(lines))
    header = lines[:first]
    reasons = []
    kind, why = header_value(header, KIND)
    if why:
        reasons.append(why)
    elif kind != "implementation":
        reasons.append(f"the issue's kind is {flat(kind)!r}, not implementation")
    named, why = header_value(header, COMPONENTS)
    if why:
        reasons.append(why)
    elif {name.strip() for name in named.split(",")} != set(components):
        reasons.append(f"the issue's components are {flat(named)!r}, not --components {','.join(components)}")
    if reasons:
        return reasons
    scopes = set()
    for subject in subjects:
        match = SCOPE.match(subject)
        if match:
            scopes.update(match.group(1).split(","))
    for component in components:
        if component not in scopes:
            reasons.append(
                f"first of its kind: no commit reachable from the base commit has a subject scoped ({component})"
            )
    return reasons


def history(commit: str, git_dir=None) -> list:
    """The subjects of every commit reachable from commit, in git_dir (the object store) when given."""
    argv = git_argv(git_dir, "-c", "log.showSignature=false", "log", "-z", "--format=%s", commit, "--")
    try:
        proc = subprocess.run(argv, capture_output=True)
    except OSError as exc:
        raise cannot_run("git", exc) from exc
    if proc.returncode != 0:
        raise InputError(f"git log failed: exit {proc.returncode}")
    return [s for s in proc.stdout.decode("utf-8", errors="replace").split("\0") if s]


def evaluate_documents(
    issue, analysis, plan_text: str, components: list, subjects: list, analysis_record=None, plan_record=None
) -> list:
    """The three document rules; issue and analysis are text, or None when not given, and the records the text of
    the analysis's and the plan's result records, or None when there is none."""
    results = []

    def rule(name: str, reasons: list) -> None:
        results.append({"rule": name, "result": "hit" if reasons else "clean", "reasons": reasons})

    if analysis is None:
        reasons = ["no analysis given (--analysis)"]
    else:
        reasons = question_reasons(analysis, "analysis", analysis_record)
    shown = read_frontmatter(plan_text)
    reasons += question_reasons(plan_text, "plan", plan_record, shown)
    rule("blocking-questions", reasons + plan_related_reasons(plan_text, plan_record, shown))

    no_issue = ["no issue document given (--issue-document)"]
    rule("acceptance-criteria", no_issue if issue is None else criteria_reasons(issue, plan_text))
    rule("first-of-kind", no_issue if issue is None else first_of_kind_reasons(issue, components, subjects))
    return results


def conclude(
    plan_text: str,
    issue,
    analysis,
    components: list,
    cfg: dict,
    subjects: list,
    screen=None,
    analysis_record=None,
    plan_record=None,
) -> tuple:
    """What the floor concludes: (rules, not_evaluated, footprint or None); screen is the screen record's text,
    or None when none is given, and the records the result records' texts beside the analysis and the plan, or
    None when there is none."""
    try:
        footprint = parse_footprint(plan_text)
    except FootprintError as error:
        footprint = None
        rules = [{"rule": "footprint", "result": "hit", "reasons": [str(error)]}]
    else:
        rules = [{"rule": "footprint", "result": "clean", "reasons": []}]
        rules += evaluate(footprint, components, cfg, screen)
    rules += evaluate_documents(issue, analysis, plan_text, components, subjects, analysis_record, plan_record)
    evaluated = [r["rule"] for r in rules]
    return rules, [name for name in RULES if name not in evaluated], footprint


# --- verdict -------------------------------------------------------------


def remove(path) -> None:
    """Delete a file if it exists; raises OSError when it cannot."""
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass


def remove_stale_verdict() -> None:
    try:
        remove(VERDICT)
    except OSError as exc:
        raise InputError(f"cannot delete the stale verdict {VERDICT}") from exc


def write_verdict(verdict: dict) -> None:
    VERDICT.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".floor.", suffix=".json", dir=VERDICT.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as out:
            out.write(json.dumps(verdict, indent=2, ensure_ascii=False) + "\n")
        os.replace(tmp, VERDICT)
    except BaseException:
        try:
            remove(tmp)
        except OSError:
            pass
        raise


def floor(argv: list) -> int:
    remove_stale_verdict()
    args = parse_args(argv)
    with job_object_store({"base": args["base"]}) as (store, commits):
        commit = commits["base"]
        data = read_plan(args["plan"])
        config, cfg = prepare(commit, args["components"], data, git_dir=store)
        if cfg["mode"] == "human":
            raise InputError(HUMAN_REFUSED)
        documents = {}
        for key, what in (("issue_document", "issue document"), ("analysis", "analysis"), ("screen", "screen record")):
            path = args[key]
            documents[key] = None if path is None else (path, read_document(path, what))
        records = {"analysis": None if args["analysis"] is None else read_record(args["analysis"])}
        records["plan"] = read_record(args["plan"])
        subjects = history(commit, git_dir=store)

    texts = {key: None if doc is None else doc[1].decode("utf-8") for key, doc in documents.items()}
    results, skipped, _ = conclude(
        data.decode("utf-8"),
        texts["issue_document"],
        texts["analysis"],
        args["components"],
        cfg,
        subjects,
        texts["screen"],
        *(None if records[key] is None else records[key].decode("utf-8") for key in ("analysis", "plan")),
    )
    hit = any(r["result"] == "hit" for r in results)
    bound = {
        key: None if doc is None else {"path": doc[0], "sha256": hashlib.sha256(doc[1]).hexdigest()}
        for key, doc in documents.items()
    }
    verdict = {
        "tool": TOOL,
        "version": VERSION,
        "plan": {"path": args["plan"], "sha256": hashlib.sha256(data).hexdigest()},
        "issue_document": bound["issue_document"],
        "analysis": bound["analysis"],
        "screen": bound["screen"],
        "components": args["components"],
        "base": {"ref": args["base"], "commit": commit},
        "config": CONFIG,
        "mode": cfg["mode"],
        "verdict": "hit" if hit else "clean",
        "rules": results,
        "not_evaluated": skipped,
    }
    write_verdict(verdict)
    for warning in mode_warnings(config):
        print(f"warning: {warning}", file=sys.stderr)
    for r in results:
        line = f"{r['result']:7} {r['rule']}"
        if r["reasons"]:
            line += f": {r['reasons'][0]}"
        print(line)
    print(f"floor: {verdict['verdict']}")
    return 1 if hit else 0


def main(argv: list) -> int:
    try:
        return floor(argv)
    except InputError as error:
        print(f"floor.py: {error}", file=sys.stderr)
        return 2
    except Exception as exc:  # a crash must never read as a hit or clean
        try:
            remove(VERDICT)
        except Exception:  # the handler itself must always end in exit 2
            pass
        print(errors.crash_line("floor.py", exc), file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
