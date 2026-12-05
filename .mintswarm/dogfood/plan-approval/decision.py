#!/usr/bin/env python3
"""Decide whether a plan needs a human, from the floor verdict and the assessment.

    decision.py --issue N --components NAMES --plan PATH --issue-document PATH
                --analysis PATH [--assessment PATH --assessment-artifact REF
                --harness NAME --model NAME] --base REF [--screen PATH]

Dogfooding stand-in for the control plane's plan-approval decision, which
combines the two layers of plan approval in code: the deterministic floor
(floor.py) and the judgement of the assess stage. Paths are relative to the
working directory, which is the worktree root. Every argument but --screen
and the four assessment arguments (--assessment, --assessment-artifact,
--harness and --model) is required; the assessment arguments are given
together or not at all: under the base config's mode `shadow` or `judged`
they are required, and under `dangerously-auto`, which runs no assessment,
they are refused. Under mode `human` neither the floor nor the decision
runs, and any run is unusable input (`mode human: the floor does not run`).
Each argument is given at most once, as `--name value`; anything else,
an empty value or a value that is an argument name is unusable input. N is a
positive decimal integer, the issue's number, and REF given to --base must
not start with `-`. The first action is to delete any stale
.mintswarm/job/outputs/decision.json; when that fails, the input is
unusable.

Inputs:

- REF given to --base, the base ref. The mode and the threshold are
  `pipeline.plan.approval.mode` and `pipeline.plan.approval.min_confidence`
  (an integer from 90 to 100, 90 when absent) of .mintswarm/config.yaml at
  the commit it resolves to, read and validated by floor.py's own code
  (loaded from the file next to this one, its `prepare`), so the
  worktree's config is never opened. NAMES given to --components, the
  issue's components comma-separated in the issue's order, must each be
  non-empty, given once and a defined component.
- PATH given to --plan, the plan, and the PATHs given to --issue-document
  and --analysis, the issue document and the analysis the floor read, all
  read as UTF-8; an unreadable one is unusable input.
- PATH given to --screen, the screen record the floor read (the session's
  .mintswarm/job/outputs/screen.json), read as UTF-8 like the documents;
  an unreadable one is unusable input.
- The result records beside the analysis and the plan (`<name>.result.json`
  for `<name>.md`), read with floor.py's own read_record when they exist,
  as floor.py reads them; an unreadable one is unusable input. The verdict
  does not bind them: the rules are recomputed with them, so a record
  added, removed or changed after the floor ran in a way that changes the
  rules makes the floor layer unusable.
- The history of the base commit, read by floor.py's own code.

The base commit, the config at it and the history are read as floor.py
reads them: through floor.py's job_object_store, from a fresh bare store in
the system temp directory, filled by a by-hash protocol v2 fetch over
`file://` that re-hashes every object, its closure then walked in the
store, under floor.py's neutral git
environment, and deleted afterwards. The trust boundary that remains is
floor.py's: ref names are resolved in the job repository, the store is
out of the stages' reach by convention only, and a forged object in the
history makes every run exit 2.
- The floor verdict, .mintswarm/job/outputs/floor.json, from floor.py.
- PATH given to --assessment, the assess stage's assessment.md, and REF
  given to --assessment-artifact, where it was published.
- --harness and --model, what the session actually ran assess on. They are
  compared with `pipeline.assess.agent` over `pipeline.agent` in the base
  config; a mismatch is recorded, and under `judged` it gives `human`.

The floor layer is usable only if the verdict is strict JSON (no duplicate
keys, NaN or Infinity) and all of these hold: its keys are floor.py's, in
order; `tool` is `mintswarm-plan-floor` and `version` is 4; `plan.sha256` is
the sha256 of the plan's bytes; `issue_document.sha256` and
`analysis.sha256` are those of the documents given here, so a verdict made
without them or with other ones does not count; `screen` is null when
--screen is not given and otherwise has the sha256 of the record given, so a
verdict made with another record, or with or without one when this run
differs, does not count; `base.commit` is the resolved base; `components`
is NAMES as a list, in the same order; `mode` is the base config's mode; every rule is {`rule`, `result`,
`reasons`} with `result` `hit` or `clean` and string reasons exactly when it
is a hit; `rules` holds floor.py's rule identifiers in order, and
`not_evaluated` is empty, or exactly the rules that read the footprint
(floor.FOOTPRINT_RULES) after a `footprint` hit; `verdict` agrees with the
rules; and `rules` and `not_evaluated` equal what floor.py's own conclude
gives for the plan, the documents, the screen record, the history and the
validated base config, recomputed here, so an edited verdict that is
consistent in itself still does not count. A usable verdict is therefore
clean only when all of floor.py's rules ran and are clean.

The judgement layer is usable only if the assessment is UTF-8 and, with
lines split at LF only and trailing CR, space and tab removed from each
(envelope_problems, which landing/collect-facts.py loads by path; landing/
judgement.py loads it too, with its own hard triggers and naming the
landing document in the problems):

- no line starts with `Risk:`;
- the first non-blank line is a `# ` title, and the next non-blank line is
  `<confidence> confidence: <reason>`, with a reason that is not empty once
  whitespace, control and format characters are removed;
- exactly one line is the fence opener ```json, closed by the next line of
  exactly three backticks; between them is the envelope, strict JSON (no
  duplicate keys, NaN or Infinity) with no string holding a lone surrogate
  (an escape such as \\ud800, which UTF-8 cannot encode), one object with
  exactly the keys `confidence`, `band`, `hard_triggers`, `reason` and
  `doubts`, in order;
- `confidence` is an integer (not a boolean) from 0 to 100, equal to the
  summary line's, and inside the range of `band`, one of the BANDS
  identifiers: `blocked` (0), `uncertain` (1-49), `needs-review` (50-79),
  `likely-safe` (80-94) or `safe` (95-100);
- `hard_triggers` holds unique HARD_TRIGGERS identifiers, and the band is
  `blocked` exactly when it holds one outside AUTHORITY_TRIGGERS (an
  unusable trigger); an authority trigger, which routes the plan to a
  person without changing the confidence, may be listed in any band;
- `reason` is a non-empty string as above;
- `doubts` holds at most 10 objects, each with exactly the non-empty strings
  `statement`, `consequence` and `resolution`, in order; `likely-safe` has
  at least one doubt and `safe` none.

The envelope's reason is the layer's only entry in `reasons`.

Problems in either layer are fixed strings that never quote the files.

`judged_decision` is `auto` only when the floor layer is usable and clean,
the judgement layer is usable with no hard trigger of either kind and a
confidence of at least `min_confidence`, and the judge's harness and model are the
configured ones (`as_configured`); otherwise `human`. Under
`dangerously-auto` the floor is the only layer: `judged_decision` is `auto`
exactly when the floor layer is usable and clean.
`decision` follows the mode: `shadow` gives `human`, and `judged` and
`dangerously-auto` give `judged_decision`. Under `shadow` and `judged` both
layers are read and recorded; under `dangerously-auto` the judgement layer
is `not-run` (not_run_layer): empty `path`, `artifact`, `harness` and
`model`, null `sha256`, `confidence` and `band`, empty lists, `expected`
as configured and `as_configured` false.

The record is .mintswarm/job/outputs/decision.json, written to a temporary
file and renamed onto it, with these keys in this order: `tool`
(`mintswarm-approval-decision`), `version` (4), `approval` (`plan`),
`subject` ({`issue`, `components`, `plan` {`path`, `sha256`}, `base`
{`ref`, `commit`}}), `mode`, `min_confidence`, `layers`, `judged_decision`,
`decision` and `reasons` (the mode's rule, each layer's outcome, with
`judgement: not run` under `dangerously-auto`, the
judgement's confidence and band, then `judgement: hard trigger …` for the
unusable triggers listed and `judgement: requires the maintainer: …` for
the authority triggers listed, or, when none is listed, a confidence below
`min_confidence`). `layers.floor` holds
`status` (`usable` or `unusable`; the judgement's may also be `not-run`), `problems`, `path`, `sha256` (of the
verdict's bytes), `verdict`, `rules` (the verdict's rule objects,
unchanged) and `not_evaluated`. `layers.judgement` holds `status`,
`problems`, `stage` (`assess`), `path`, `sha256`, `artifact`, `harness`,
`model`, `expected` ({`harness`, `model`}), `as_configured`, `confidence`,
`band` (the identifier), `hard_triggers`, `doubts` and `reasons`. A field that cannot be filled, including the content of an
unusable layer, is null, or [] for a list.

One status line goes to stderr, with the band and confidence, `not run` or
`unusable`, after a `warning: …` line for each mode the base
config sets to `dangerously-auto` (floor.py's mode_warnings).
After the record is written, the issue comment the session posts goes to
stdout, in two cases only:

- for `auto`, the auto-approval comment: it says the plan was approved
  without a human, the mode and base commit, the floor result, the
  Package rows, the judgement rows, the assessment artifact and who
  judged (under `dangerously-auto`, in place of those two, one Assessment
  row saying no assessment ran), the glossary part, and how to veto;
- in `shadow` mode, the shadow-record comment: the plan's path, sha256 and
  footprint in brief, the assess harness, model and artifact and whether
  they are as configured, the judgement rows, the floor's base, result,
  exit code and hit and clean rules, the Package rows, `judged_decision`
  and `decision`, and a pending maintainer decision.

The judgement rows are `Confidence` (the band's display name and the score
as `<name> · <score>`, then ` · requires the maintainer: ` and the
authority triggers listed when there are any, the threshold and the reason,
or `unusable` with the problems), and for a usable judgement `Hard triggers`
(the unusable triggers listed, or `none`) and one `Doubt` row per doubt
(its statement, consequence if wrong and resolution).

The glossary part lists what the approval commits to the glossary, as
"Glossary changes in a package" in README.md defines it: the plan's
`## Glossary` section, read as `mintswarm-runner tool glossary propose
--changes-from` reads it (section_changes, changes_of), against the
glossary at the base commit, .mintswarm/glossary.yaml or the *.yaml files
right under .mintswarm/glossary/, read from the same object store. It is
GLOSSARY_HEADING, a blank line and one `Adds` row per entry of `terms` no
entry of the glossary has by its term, ignoring case (the term, its kind
and its definition), one `Changes` row per other entry (the term, its kind,
its new definition, the definition it replaces, its old kind when that
differs, and the aliases, `see`, `not` and `replaces` it gains or loses),
and one `Removes` row per term of `remove` (with the definition the
glossary has for it, or that it has none). A section that is `None.`,
empty or missing, or a block that lists nothing, gives NO_GLOSSARY_CHANGES;
a section or block `propose` would refuse gives UNUSABLE_GLOSSARY_SECTION,
listing none of it; a glossary at the base that git cannot read, that is
both the file and the directory, or with a file that is not a glossary
gives UNUSABLE_GLOSSARY.

The Package rows are one `Package` row per entry of the footprint's
new_dependencies, none when the footprint is unreadable: its name and
manifest, and the screen record's entry for that (name, manifest), each
record entry used once: the version, the status (with its reason when
`unscreened`), the disqualifiers with the advisory ids and the name a
typosquat imitates, or `none`, and in brief the direct and transitive
dependencies, the publisher and `publisher_changed`, and `age_days` and
`releases`. A row says instead that there is no screen record, that the
record is not usable (as floor.py's parse_screen reads it) or that the
package is not in it. The record is not part of decision.json.

Model and session text in either, the screen record's and the footprint's
package text and the glossary part's terms and definitions among it, is
flattened to one line, stripped of control and
format characters, its backticks replaced, cut to 600 characters and marked
`… (truncated)` when cut, and set in a code span; layer problems are this
script's fixed strings. Nothing else is ever printed to stdout.

Exits 0 for `auto` and 1 for `human`. Exits 2 on unusable input, with no
record unless a stale one could not be deleted: bad arguments, an
unresolvable base ref, a partial clone, a failed fetch into the object store
(a forged or missing object, a shallow history), no config at it, an invalid
config, plan mode `human`, assessment arguments the mode refuses or lacks,
an empty, repeated or unknown component name, an unreadable plan,
issue document, analysis or screen record, git or yq missing or failing
(reading the history too), a record that cannot be deleted or written, or
any unexpected error. A missing
or unusable verdict or assessment is not unusable input: it gives a record
with that layer unusable. The interpreter itself exits 1 when it crashes
outside main(), so exit 0 counts only together with a record whose
`decision` is `auto`; exit 2 never comes with a valid record, and exit 2 or
no record counts as `human`. Standard library only, apart from running git
and yq through floor.py's helpers."""

import hashlib
import importlib.util
import json
import os
import re
import sys
import tempfile
import unicodedata
from pathlib import Path
from types import ModuleType

RECORD = Path(".mintswarm/job/outputs/decision.json")
VERDICT = Path(".mintswarm/job/outputs/floor.json")
FLOOR = Path(__file__).resolve().parent / "floor.py"
TOOL = "mintswarm-approval-decision"
VERSION = 4
FLOOR_TOOL = "mintswarm-plan-floor"
FLOOR_VERSION = 4
FLOOR_KEYS = [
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
# The assess stage's named bands: identifier -> (display name, lowest, highest confidence).
BANDS = {
    "blocked": ("Blocked", 0, 0),
    "uncertain": ("Uncertain", 1, 49),
    "needs-review": ("Needs review", 50, 79),
    "likely-safe": ("Likely safe", 80, 94),
    "safe": ("Safe", 95, 100),
}
HARD_TRIGGERS = (
    "criterion-not-met",
    "outside-scope",
    "not-revertible",
    "credentials",
    "weakens-safeguard",
    "undeclared-high",
)
# The hard triggers that only route the plan to a person: listed in any band, never forcing `blocked`.
AUTHORITY_TRIGGERS = ("not-revertible", "credentials", "weakens-safeguard", "undeclared-high")
ENVELOPE_KEYS = ["confidence", "band", "hard_triggers", "reason", "doubts"]
DOUBT_KEYS = ["statement", "consequence", "resolution"]
MAX_DOUBTS = 10
FENCE_OPEN = "```json"
FENCE_CLOSE = "```"
SPAN_LIMIT = 600
SPAN_MARK = " … (truncated)"
REQUIRED = (
    "--issue",
    "--components",
    "--plan",
    "--issue-document",
    "--analysis",
    "--base",
)
# Given together or not at all: required under shadow and judged, refused under dangerously-auto.
ASSESSMENT = ("--assessment", "--assessment-artifact", "--harness", "--model")
OPTIONAL = ASSESSMENT + ("--screen",)
ARGS = REQUIRED + OPTIONAL
USAGE = (
    "usage: decision.py --issue N --components NAMES --plan PATH --issue-document PATH "
    "--analysis PATH [--assessment PATH --assessment-artifact REF --harness NAME --model NAME] "
    "--base REF [--screen PATH]"
)
MODE_REASONS = {
    "shadow": "mode shadow: every plan goes to a human; judged_decision is recorded for comparison",
    "judged": "mode judged: the decision is judged_decision",
    "dangerously-auto": "mode dangerously-auto: no assessment runs; a clean floor approves without a human",
}
ASSESSMENT_REFUSED = "mode dangerously-auto runs no assessment"
SUMMARY = re.compile(r"(0|[1-9][0-9]{0,2}) confidence: (.*)", re.DOTALL)

floor: ModuleType  # floor.py, set by main() before anything uses it


class InputError(Exception):
    """Unusable input: exit 2, no record."""


def load_floor() -> ModuleType:
    sys.dont_write_bytecode = True  # leave no __pycache__ next to floor.py
    spec = importlib.util.spec_from_file_location("msw_plan_floor", FLOOR)
    if spec is None or spec.loader is None:
        raise InputError(f"cannot load {FLOOR}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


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
    if any(name in args for name in ASSESSMENT):
        missing = [name for name in ASSESSMENT if name not in args]
        if missing:
            raise InputError(f"missing {', '.join(missing)}; {USAGE}")
    if not re.fullmatch(r"[1-9][0-9]*", args["--issue"]):
        raise InputError(f"--issue must be a positive decimal integer: {args['--issue']!r}")
    if args["--base"].startswith("-"):
        raise InputError(f"--base must not start with '-': {args['--base']!r}")
    return {
        "issue": int(args["--issue"]),
        "components": args["--components"].split(","),
        "plan": args["--plan"],
        "issue_document": args["--issue-document"],
        "analysis": args["--analysis"],
        "assessment": args.get("--assessment"),
        "artifact": args.get("--assessment-artifact"),
        "base": args["--base"],
        "harness": args.get("--harness"),
        "model": args.get("--model"),
        "screen": args.get("--screen"),
    }


def expected_judge(config: dict) -> dict:
    """The assess harness and model the base config names; null where it names none."""
    pipeline = config.get("pipeline")
    pipeline = pipeline if isinstance(pipeline, dict) else {}
    default = pipeline.get("agent")
    default = default if isinstance(default, dict) else {}
    block = pipeline.get("assess")
    block = block if isinstance(block, dict) else {}
    assess = block.get("agent")
    assess = assess if isinstance(assess, dict) else {}
    expected = {}
    for key in ("harness", "model"):
        value = assess.get(key, default.get(key))
        expected[key] = value if isinstance(value, str) else None
    return expected


# --- floor layer ---------------------------------------------------------


def is_rule(item) -> bool:
    if not isinstance(item, dict) or list(item) != ["rule", "result", "reasons"]:
        return False
    if not isinstance(item["rule"], str) or item["result"] not in ("hit", "clean"):
        return False
    reasons = item["reasons"]
    if not isinstance(reasons, list) or not all(isinstance(r, str) for r in reasons):
        return False
    return (item["result"] == "hit") == bool(reasons)


def bound(value, sha: str) -> bool:
    return isinstance(value, dict) and value.get("sha256") == sha


def verdict_problems(verdict, plan_sha: str, commit: str, components: list, mode: str, documents: dict) -> list:
    if not isinstance(verdict, dict):
        return ["the floor verdict is not a JSON object"]
    if list(verdict) != FLOOR_KEYS:
        return ["the floor verdict's keys are not floor.py's, in order"]
    problems = []
    if verdict["tool"] != FLOOR_TOOL or type(verdict["version"]) is not int or verdict["version"] != FLOOR_VERSION:
        problems.append("the floor verdict's tool or version is not floor.py's")
    plan = verdict["plan"]
    if not isinstance(plan, dict) or plan.get("sha256") != plan_sha:
        problems.append("the floor verdict's plan.sha256 does not match the plan")
    if not bound(verdict["issue_document"], documents["issue_document"]):
        problems.append("the floor verdict's issue_document does not match --issue-document")
    if not bound(verdict["analysis"], documents["analysis"]):
        problems.append("the floor verdict's analysis does not match --analysis")
    screen = verdict["screen"]
    if not (screen is None if documents["screen"] is None else bound(screen, documents["screen"])):
        problems.append("the floor verdict's screen does not match --screen")
    base = verdict["base"]
    if not isinstance(base, dict) or base.get("commit") != commit:
        problems.append("the floor verdict's base.commit does not match the base")
    if verdict["components"] != components:
        problems.append("the floor verdict's components do not match --components")
    if verdict["mode"] != mode:
        problems.append("the floor verdict's mode does not match the base config")
    rules = verdict["rules"]
    skipped = verdict["not_evaluated"]
    if not isinstance(rules, list) or not all(is_rule(r) for r in rules):
        problems.append("the floor verdict's rules are not well formed")
        return problems
    if not isinstance(skipped, list) or not all(isinstance(s, str) for s in skipped):
        problems.append("the floor verdict's not_evaluated is not a list of rule identifiers")
        return problems
    names = [r["rule"] for r in rules]
    if skipped not in ([], list(floor.FOOTPRINT_RULES)) or names != [n for n in floor.RULES if n not in skipped]:
        problems.append(
            "the floor verdict's rule identifiers are not floor.py's, in order, "
            "with none or only the footprint rules not evaluated"
        )
        return problems
    if skipped and rules[0]["result"] != "hit":
        problems.append("the floor verdict skips rules without a footprint hit")
    hit = any(r["result"] == "hit" for r in rules)
    if verdict["verdict"] != ("hit" if hit else "clean"):
        problems.append("the floor verdict's verdict does not agree with its rules")
    return problems


def floor_rules(
    plan: bytes,
    issue: bytes,
    analysis: bytes,
    components: list,
    cfg: dict,
    commit: str,
    git_dir=None,
    screen=None,
    analysis_record=None,
    plan_record=None,
) -> tuple:
    """What floor.py concludes for these inputs: (rules, not_evaluated, footprint or None).

    The history is read from git_dir, the object store, when given; screen is the screen record's bytes, or None
    when --screen is not given, and the records the bytes of the result records beside the analysis and the
    plan, or None when there is none."""
    subjects = floor.history(commit, git_dir=git_dir)
    records = (None if record is None else record.decode("utf-8") for record in (analysis_record, plan_record))
    return floor.conclude(
        plan.decode("utf-8"),
        issue.decode("utf-8"),
        analysis.decode("utf-8"),
        components,
        cfg,
        subjects,
        None if screen is None else screen.decode("utf-8"),
        *records,
    )


def floor_layer(plan_sha: str, commit: str, components: list, mode: str, documents: dict, expected: tuple) -> dict:
    layer = {
        "status": "unusable",
        "problems": [],
        "path": str(VERDICT),
        "sha256": None,
        "verdict": None,
        "rules": [],
        "not_evaluated": [],
    }
    try:
        data = VERDICT.read_bytes()
    except FileNotFoundError:
        layer["problems"] = ["the floor verdict is missing"]
        return layer
    except OSError:
        layer["problems"] = ["the floor verdict cannot be read"]
        return layer
    layer["sha256"] = sha256(data)
    try:
        verdict = floor.strict_json(data.decode("utf-8"))
    except (UnicodeDecodeError, ValueError, RecursionError):
        layer["problems"] = ["the floor verdict is not strict JSON"]
        return layer
    problems = verdict_problems(verdict, plan_sha, commit, components, mode, documents)
    if not problems and (verdict["rules"], verdict["not_evaluated"]) != expected:
        problems = ["the floor verdict's rules differ from what floor.py gives for this plan and base"]
    if problems:
        layer["problems"] = problems
        return layer
    layer.update(
        status="usable", verdict=verdict["verdict"], rules=verdict["rules"], not_evaluated=verdict["not_evaluated"]
    )
    return layer


# --- judgement layer -----------------------------------------------------


def is_text(value) -> bool:
    """A string that is not empty once whitespace, control and format characters are removed."""
    return isinstance(value, str) and bool(inert(value))


def envelope_fields(envelope, triggers=HARD_TRIGGERS, noun="assessment", authority=AUTHORITY_TRIGGERS) -> list:
    """Problems with the envelope's parsed content, as fixed strings naming the document by `noun`.

    The band is `blocked` exactly when `hard_triggers` lists a trigger outside `authority`.
    """
    if not isinstance(envelope, dict) or list(envelope) != ENVELOPE_KEYS:
        return [f"the {noun}'s envelope is not an object with exactly " + ", ".join(ENVELOPE_KEYS) + ", in order"]
    confidence = envelope["confidence"]
    band = envelope["band"]
    if type(confidence) is not int or not 0 <= confidence <= 100:
        return [f"the {noun}'s confidence is not an integer from 0 to 100"]
    if not isinstance(band, str) or band not in BANDS:
        return [f"the {noun}'s band is not one of " + ", ".join(BANDS)]
    _, low, high = BANDS[band]
    if not low <= confidence <= high:
        return [f"the {noun}'s confidence is outside its band's range"]
    hard = envelope["hard_triggers"]
    if not isinstance(hard, list) or not all(isinstance(t, str) and t in triggers for t in hard):
        return [f"the {noun}'s hard_triggers is not a list of known hard trigger identifiers"]
    if len(set(hard)) != len(hard):
        return [f"the {noun}'s hard_triggers repeats a trigger"]
    if any(t not in authority for t in hard) != (band == "blocked"):
        return [f"the {noun}'s band must be blocked exactly when hard_triggers lists an unusable trigger"]
    if not is_text(envelope["reason"]):
        return [f"the {noun}'s envelope gives no reason"]
    doubts = envelope["doubts"]
    if not isinstance(doubts, list) or len(doubts) > MAX_DOUBTS:
        return [f"the {noun}'s doubts is not a list of at most {MAX_DOUBTS}"]
    for doubt in doubts:
        if not isinstance(doubt, dict) or list(doubt) != DOUBT_KEYS or not all(is_text(doubt[k]) for k in DOUBT_KEYS):
            return ["a doubt is not an object with exactly non-empty " + ", ".join(DOUBT_KEYS) + ", in order"]
    if band == "likely-safe" and not doubts:
        return [f"the {noun}'s band is likely-safe without a doubt"]
    if band == "safe" and doubts:
        return [f"the {noun}'s band is safe with a doubt"]
    return []


def after_frontmatter(text: str) -> str:
    """The text after a leading frontmatter block, or all of it: line 1 is exactly `---` and the
    block ends at the next line that is exactly `---`."""
    if not text.startswith("---\n"):
        return text
    offset = 4
    while True:
        end = text.find("\n", offset)
        line = text[offset:] if end < 0 else text[offset:end]
        if line == "---":
            return "" if end < 0 else text[end + 1 :]
        if end < 0:
            return text
        offset = end + 1


def envelope_problems(text: str, triggers=HARD_TRIGGERS, noun="assessment", authority=AUTHORITY_TRIGGERS) -> tuple:
    """(problems, fields) for a document's text; fields is the envelope's object, or None when unusable.

    `triggers` are the hard trigger identifiers the envelope may name, `authority` those of them that
    never force `blocked`, and `noun` names the document in the problems; the defaults are the assess
    stage's. The rules apply to the text after a leading frontmatter block, or to the whole text.
    """
    text = after_frontmatter(text)
    lines = [line.rstrip("\r \t") for line in text.split("\n")]
    if any(line.startswith("Risk:") for line in lines):
        return [f"the {noun} has a line starting with 'Risk:'"], None
    content = [line for line in lines if line.strip()]
    if not content or not content[0].startswith("# "):
        return [f"the {noun} does not start with a '# ' title"], None
    summary = SUMMARY.fullmatch(content[1]) if len(content) > 1 else None
    if summary is None:
        return [f"the line after the {noun}'s title is not '<confidence> confidence: <reason>'"], None
    if not inert(summary.group(2)):
        return [f"the {noun}'s summary gives no reason"], None
    opens = [i for i, line in enumerate(lines) if line == FENCE_OPEN]
    if not opens:
        return [f"the {noun} has no envelope"], None
    if len(opens) > 1:
        return [f"the {noun} has more than one envelope"], None
    start = opens[0] + 1
    closes = [i for i in range(start, len(lines)) if lines[i] == FENCE_CLOSE]
    if not closes:
        return [f"the {noun}'s envelope is not closed"], None
    try:
        envelope = floor.strict_json("\n".join(lines[start : closes[0]]))
    except (ValueError, RecursionError):
        return [f"the {noun}'s envelope is not strict JSON"], None
    try:
        json.dumps(envelope, ensure_ascii=False).encode("utf-8")
    except UnicodeEncodeError:  # a \uD800-style escape decodes to a lone surrogate
        return [f"the {noun}'s envelope holds a string with a lone surrogate"], None
    problems = envelope_fields(envelope, triggers, noun, authority)
    if problems:
        return problems, None
    if int(summary.group(1)) != envelope["confidence"]:
        return [f"the {noun}'s summary confidence differs from its envelope"], None
    return [], envelope


def not_run_layer(expected: dict) -> dict:
    """The judgement layer under dangerously-auto, which runs no assessment."""
    return {
        "status": "not-run",
        "problems": [],
        "stage": "assess",
        "path": "",
        "sha256": None,
        "artifact": "",
        "harness": "",
        "model": "",
        "expected": expected,
        "as_configured": False,
        "confidence": None,
        "band": None,
        "hard_triggers": [],
        "doubts": [],
        "reasons": [],
    }


def judgement_layer(args: dict, expected: dict) -> dict:
    layer = {
        "status": "unusable",
        "problems": [],
        "stage": "assess",
        "path": args["assessment"],
        "sha256": None,
        "artifact": args["artifact"],
        "harness": args["harness"],
        "model": args["model"],
        "expected": expected,
        "as_configured": args["harness"] == expected["harness"] and args["model"] == expected["model"],
        "confidence": None,
        "band": None,
        "hard_triggers": [],
        "doubts": [],
        "reasons": [],
    }
    try:
        data = Path(args["assessment"]).read_bytes()
    except FileNotFoundError:
        layer["problems"] = ["the assessment is missing"]
        return layer
    except OSError:
        layer["problems"] = ["the assessment cannot be read"]
        return layer
    layer["sha256"] = sha256(data)
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        layer["problems"] = ["the assessment is not UTF-8"]
        return layer
    problems, envelope = envelope_problems(text)
    if problems:
        layer["problems"] = problems
        return layer
    layer.update(
        status="usable",
        confidence=envelope["confidence"],
        band=envelope["band"],
        hard_triggers=envelope["hard_triggers"],
        doubts=envelope["doubts"],
        reasons=[envelope["reason"]],
    )
    return layer


# --- decision ------------------------------------------------------------


def floor_result(layer: dict) -> str:
    if layer["status"] != "usable":
        return "unusable"
    return layer["verdict"]


def hit_rules(layer: dict) -> list:
    return [r["rule"] for r in layer["rules"] if r["result"] == "hit"]


def decide(mode: str, min_confidence: int, floor_: dict, judgement: dict) -> tuple:
    clean = floor_result(floor_) == "clean"
    usable = judgement["status"] == "usable"
    not_run = judgement["status"] == "not-run"
    confident = usable and not judgement["hard_triggers"] and judgement["confidence"] >= min_confidence
    # With no judgement, the floor is the only layer, so its decision is the judged one.
    judged = "auto" if clean and (not_run or (confident and judgement["as_configured"])) else "human"
    decision = {"shadow": "human", "judged": judged, "dangerously-auto": judged}[mode]
    reasons = [MODE_REASONS[mode]]
    result = floor_result(floor_)
    if result == "clean":
        reasons.append(f"floor: clean, {len(floor_['rules'])} of {len(floor.RULES)} rules")
    elif result == "hit":
        reasons.append(f"floor: hit on {', '.join(hit_rules(floor_))}")
    else:
        reasons.append("floor: unusable")
    if not_run:
        reasons.append("judgement: not run")
    elif usable:
        reasons.append(f"judgement: confidence {judgement['confidence']} (band {judgement['band']})")
        unusable = [t for t in judgement["hard_triggers"] if t not in AUTHORITY_TRIGGERS]
        authority = [t for t in judgement["hard_triggers"] if t in AUTHORITY_TRIGGERS]
        if unusable:
            reasons.append(f"judgement: hard trigger {', '.join(unusable)}")
        if authority:
            reasons.append(f"judgement: requires the maintainer: {', '.join(authority)}")
        if not judgement["hard_triggers"] and judgement["confidence"] < min_confidence:
            reasons.append(f"judgement: confidence below min_confidence {min_confidence}")
    else:
        reasons.append("judgement: unusable")
    if not not_run and not judgement["as_configured"]:
        reasons.append("judgement: harness or model not as configured")
    reasons.append(f"judged_decision: {judged}")
    return judged, decision, reasons


# --- comment -------------------------------------------------------------


def inert(text) -> str:
    """Text on one line, without control or format characters or backticks."""
    flat = " ".join(str(text).split())
    flat = "".join(c for c in flat if unicodedata.category(c) not in ("Cc", "Cf", "Zl", "Zp"))
    return " ".join(flat.replace("`", "'").split())


def span(text) -> str:
    """Model or session text as one bounded, inert Markdown code span."""
    flat = inert(text)
    if len(flat) > SPAN_LIMIT:
        flat = flat[:SPAN_LIMIT].rstrip() + SPAN_MARK
    return f"`{flat}`" if flat else "`(empty)`"


def floor_line(layer: dict) -> str:
    result = floor_result(layer)
    if result == "clean":
        return f"clean, {len(layer['rules'])} of {len(floor.RULES)} rules"
    if result == "hit":
        return "hit on " + ", ".join(f"`{rule}`" for rule in hit_rules(layer))
    return "unusable"


def confidence_line(layer: dict, min_confidence: int, authority=AUTHORITY_TRIGGERS) -> str:
    """The band and score, then ` · requires the maintainer: …` for the authority triggers listed."""
    if layer["status"] == "usable":
        name = BANDS[layer["band"]][0]
        listed = ", ".join(f"`{t}`" for t in layer["hard_triggers"] if t in authority)
        requires = f" · requires the maintainer: {listed}" if listed else ""
        return (
            f"`{name} · {layer['confidence']}`{requires} (min_confidence {min_confidence}), "
            f"{span(layer['reasons'][0])}"
        )
    return f"unusable (min_confidence {min_confidence})"


def judgement_rows(layer: dict, min_confidence: int, suffix: str = "", authority=AUTHORITY_TRIGGERS) -> list:
    """The Confidence, Hard triggers and Doubt rows of a comment.

    The Confidence row names the authority triggers listed; the Hard triggers row the unusable ones.
    """
    rows = [f"- **Confidence:** {confidence_line(layer, min_confidence, authority)}{suffix}"]
    if layer["status"] != "usable":
        return rows
    triggers = ", ".join(f"`{t}`" for t in layer["hard_triggers"] if t not in authority) or "none"
    rows.append(f"- **Hard triggers:** {triggers}")
    for doubt in layer["doubts"]:
        rows.append(
            f"- **Doubt:** {span(doubt['statement'])}; if wrong: {span(doubt['consequence'])}; "
            f"resolved by: {span(doubt['resolution'])}"
        )
    return rows


def evidence(value) -> str:
    """A value of the screen record as a code span: `unknown` when absent, JSON's words for booleans."""
    if value is None:
        return "`unknown`"
    if isinstance(value, bool):
        return "`true`" if value else "`false`"
    return span(value)


def field(container, key: str):
    """container[key] when container is a mapping, else None."""
    return container.get(key) if isinstance(container, dict) else None


def disqualifier_text(package: dict) -> str:
    """The package's disqualifiers, each with its advisory ids or the name it imitates, or `none`."""
    problems = package.get("problems")
    parts = []
    for item in package["disqualifiers"]:
        text = f"`{item}`"  # one of floor.DISQUALIFIERS, checked by floor.parse_screen
        if item == "advisory":
            advisories = field(problems, "advisories")
            ids = [field(a, "id") for a in advisories] if isinstance(advisories, list) else []
            ids = [i for i in ids if i is not None]
            if ids:
                text += " (" + ", ".join(span(i) for i in ids) + ")"
        elif item == "typosquat" and field(problems, "typosquat_of") is not None:
            text += f" of {span(field(problems, 'typosquat_of'))}"
        parts.append(text)
    return ", ".join(parts) or "none"


def package_row(dep: dict, package) -> str:
    """The Package row of one declared package: its screen results, or why there are none."""
    head = f"- **Package:** {span(dep['name'])} in {span(dep['manifest'])}"
    if isinstance(package, str):
        return f"{head}: {package}"
    status = f"`{package['status']}`"  # screened or unscreened, checked by floor.parse_screen
    if package["status"] == "unscreened":
        status += f" ({span(package['reason'])})"
    dependencies = package.get("dependencies")
    author = package.get("author")
    establishment = package.get("establishment")
    return (
        f"{head}, version {evidence(package.get('version'))}; status {status}; "
        f"disqualifiers: {disqualifier_text(package)}; "
        f"dependencies {evidence(field(dependencies, 'direct'))} direct, "
        f"{evidence(field(dependencies, 'transitive'))} transitive; "
        f"publisher {evidence(field(author, 'publisher'))}, "
        f"publisher_changed {evidence(field(author, 'publisher_changed'))}; "
        f"age_days {evidence(field(establishment, 'age_days'))}, "
        f"releases {evidence(field(establishment, 'releases'))}"
    )


def package_rows(screen, footprint) -> list:
    """One Package row per declared package of the footprint (none when it is unreadable), from the screen
    record's text, or None when --screen is not given."""
    if footprint is None or not footprint["new_dependencies"]:
        return []
    declared = footprint["new_dependencies"]
    if screen is None:
        return [package_row(dep, "no screen record (`--screen`)") for dep in declared]
    try:
        record = floor.parse_screen(screen)
    except floor.ScreenError:
        return [package_row(dep, "the screen record is not usable") for dep in declared]
    listed = list(record["packages"])
    rows = []
    for dep in declared:
        package = next((p for p in listed if (p["name"], p["manifest"]) == (dep["name"], dep["manifest"])), None)
        if package is None:
            rows.append(package_row(dep, "not in the screen record"))
            continue
        listed.remove(package)
        rows.append(package_row(dep, package))
    return rows


# --- glossary --------------------------------------------------------------

GLOSSARY_FILE = ".mintswarm/glossary.yaml"
GLOSSARY_DIR = ".mintswarm/glossary"
GLOSSARY_SECTION = "## Glossary"
NO_GLOSSARY_CHANGES = "No glossary changes."
UNUSABLE_GLOSSARY_SECTION = (
    "The plan's `## Glossary` section is unusable, so `propose` would refuse it; none of it is listed here."
)
UNUSABLE_GLOSSARY = "The glossary at the base commit is unusable, so the plan's glossary changes are not listed here."
GLOSSARY_HEADING = "Glossary changes this approval commits, against the glossary at the base commit:"
ENTRY_LINES = ("aliases", "see", "not", "replaces")
ENTRY_STRINGS = ("refs", "symbols")
ENTRY_KEYS = ("term", "definition", "kind", *ENTRY_LINES, *ENTRY_STRINGS)
TERM_KINDS = ("domain", "project")
REGULAR_MODES = ("100644", "100755")


class GlossaryError(Exception):
    """A glossary section, changes block or glossary file that is not usable."""


def rust_space(c: str) -> bool:
    """Whether c is whitespace as Rust's char::is_whitespace has it: Python's, without U+001C to U+001F."""
    return c.isspace() and c not in "\x1c\x1d\x1e\x1f"


def rust_strip(text: str, start: bool = True, end: bool = True) -> str:
    """text without leading and trailing whitespace, as Rust's trim, trim_start and trim_end take it."""
    i, j = 0, len(text)
    while start and i < j and rust_space(text[i]):
        i += 1
    while end and j > i and rust_space(text[j - 1]):
        j -= 1
    return text[i:j]


def rust_lines(text: str) -> list:
    """text split as Rust's str::lines splits it: at LF, a CR right before an LF dropped, no last empty line."""
    pieces = text.split("\n")
    last = pieces.pop()
    lines = [piece[:-1] if piece.endswith("\r") else piece for piece in pieces]
    return lines + [last] if last else lines


def section_changes(markdown: str):
    """The text of the plan's `## Glossary` section's one ```yaml block, or None when the section is
    `None.`, empty or absent; GlossaryError otherwise. mintswarm_glossary::changes::section_changes."""
    lines = rust_lines(markdown)
    fence = None
    headings = []
    for i, line in enumerate(lines):
        trimmed = rust_strip(line, end=False)
        mark = trimmed[:1] if trimmed[:1] in ("`", "~") else None
        run = len(trimmed) - len(trimmed.lstrip(mark)) if mark else 0
        if fence is not None:
            if mark == fence[0] and run >= fence[1] and rust_strip(trimmed[run:]) == "":
                fence = None
        elif mark is not None and run >= 3:
            fence = (mark, run)
        elif line.startswith("# ") or line.startswith("## "):
            headings.append(i)
    sections = [i for i in headings if rust_strip(lines[i], start=False) == GLOSSARY_SECTION]
    if not sections:
        return None
    if len(sections) > 1:
        raise GlossaryError("more than one section")
    start = sections[0]
    end = next((i for i in headings if i > start), len(lines))
    body = lines[start + 1 : end]
    blocks = []
    nones = 0
    at = 0
    while at < len(body):
        line = rust_strip(body[at], start=False)
        at += 1
        if rust_strip(line) == "":
            continue
        if line == "None.":
            nones += 1
            continue
        if line == "```yaml":
            close = next((k for k in range(at, len(body)) if rust_strip(body[k], start=False) == "```"), None)
            if close is None:
                raise GlossaryError("the block is not closed")
            blocks.append("".join(f"{l}\n" for l in body[at:close]))
            at = close + 1
            continue
        raise GlossaryError("neither None. nor a block")
    if not blocks and nones <= 1:
        return None
    if len(blocks) == 1 and nones == 0:
        return blocks[0]
    raise GlossaryError("more than one block or None.")


def yaml_value(text: str):
    """text read as YAML, through yq into strict JSON; GlossaryError when it is not."""
    try:
        return floor.strict_json(floor.run(["yq", "-p=yaml", "-o=json", "."], text.encode("utf-8")).decode("utf-8"))
    except (floor.InputError, UnicodeDecodeError, ValueError, RecursionError) as exc:
        raise GlossaryError("not YAML") from exc


def is_line(value) -> bool:
    """A tenets Line: a non-empty string without a line feed."""
    return isinstance(value, str) and value != "" and "\n" not in value


def entry_of(value) -> dict:
    """A glossary entry as mintswarm_domain::glossary::Entry reads it, its lists filled in; GlossaryError
    when it is not one."""
    if not isinstance(value, dict) or any(key not in ENTRY_KEYS for key in value):
        raise GlossaryError("not an entry")
    if not is_line(value.get("term")) or not isinstance(value.get("definition"), str):
        raise GlossaryError("not an entry")
    if value.get("kind") not in TERM_KINDS:
        raise GlossaryError("not an entry")
    entry = {"term": value["term"], "definition": value["definition"], "kind": value["kind"]}
    for key, check in [(k, is_line) for k in ENTRY_LINES] + [(k, lambda v: isinstance(v, str)) for k in ENTRY_STRINGS]:
        items = value.get(key, [])
        if not isinstance(items, list) or not all(check(item) for item in items):
            raise GlossaryError("not an entry")
        entry[key] = items
    return entry


def changes_of(text: str) -> tuple:
    """A changes block as (terms, remove), as mintswarm_glossary::changes::parse_changes reads it."""
    value = yaml_value(text)
    if not isinstance(value, dict) or any(key not in ("terms", "remove") for key in value):
        raise GlossaryError("not a changes block")
    terms, remove = value.get("terms", []), value.get("remove", [])
    if not isinstance(terms, list) or not isinstance(remove, list) or not all(is_line(t) for t in remove):
        raise GlossaryError("not a changes block")
    return [entry_of(entry) for entry in terms], remove


def is_glossary_path(path: str) -> bool:
    """Whether path is the glossary file or a *.yaml file right under the glossary directory."""
    if path == GLOSSARY_FILE:
        return True
    name = path[len(GLOSSARY_DIR) + 1 :] if path.startswith(GLOSSARY_DIR + "/") else None
    return name is not None and "/" not in name and name.endswith(".yaml")


def glossary_files(commit: str, store: str):
    """The glossary files at commit in the store, as (path, bytes) in the tree's order; None when git cannot
    read them."""
    try:
        listing = floor.run(floor.git_argv(store, "ls-tree", "-r", "-z", "--full-tree", commit))
        files = []
        for record in listing.split(b"\0"):
            if not record:
                continue
            meta, _, raw = record.partition(b"\t")
            mode, _, rest = meta.decode("ascii").partition(" ")
            oid = rest.partition(" ")[2]
            try:
                path = raw.decode("utf-8")
            except UnicodeDecodeError:
                continue
            if mode in REGULAR_MODES and is_glossary_path(path):
                files.append((path, floor.run(floor.git_argv(store, "cat-file", "blob", oid))))
        return files
    except (floor.InputError, UnicodeDecodeError):
        return None


def base_entries(files: list) -> list:
    """The entries of the glossary files, the glossary file first and then the others in path order;
    GlossaryError when both the file and the directory are there, or a file is not a glossary."""
    files = sorted(files, key=lambda f: (f[0] != GLOSSARY_FILE, f[0]))
    if any(path == GLOSSARY_FILE for path, _ in files) and len(files) > 1:
        raise GlossaryError("a file and a directory")
    entries = []
    for _, data in files:
        try:
            value = yaml_value(data.decode("utf-8"))
        except UnicodeDecodeError as exc:
            raise GlossaryError("not UTF-8") from exc
        if not isinstance(value, dict) or list(value) != ["terms"] or not isinstance(value["terms"], list):
            raise GlossaryError("not a glossary")
        entries.extend(entry_of(entry) for entry in value["terms"])
    return entries


def spans(items) -> str:
    return ", ".join(span(item) for item in items)


def change_row(entry: dict, old: dict) -> str:
    """The Changes row of entry, which replaces old."""
    row = (
        f"- **Changes:** {span(entry['term'])} ({entry['kind']}): {span(entry['definition'])}; "
        f"was {span(old['definition'])}"
    )
    if entry["kind"] != old["kind"]:
        row += f"; kind was {old['kind']}"
    for name in ENTRY_LINES:
        gained = [item for item in entry[name] if item not in old[name]]
        lost = [item for item in old[name] if item not in entry[name]]
        if gained:
            row += f"; gains {name} {spans(gained)}"
        if lost:
            row += f"; loses {name} {spans(lost)}"
    return row


def glossary_part(plan: bytes, files) -> list:
    """The glossary part of the auto-approval comment for the plan, against the glossary files at the base
    commit (None when they could not be read): rules::render::glossary::glossary_part."""
    try:
        block = section_changes(plan.decode("utf-8"))
        if block is None:
            return [NO_GLOSSARY_CHANGES]
        terms, remove = changes_of(block)
    except (UnicodeDecodeError, GlossaryError):
        return [UNUSABLE_GLOSSARY_SECTION]
    if not terms and not remove:
        return [NO_GLOSSARY_CHANGES]
    try:
        if files is None:
            raise GlossaryError("unreadable")
        entries = base_entries(files)
    except GlossaryError:
        return [UNUSABLE_GLOSSARY]

    def find(term: str):
        return next((e for e in entries if e["term"].lower() == term.lower()), None)

    adds, changed = [], []
    for entry in terms:
        old = find(entry["term"])
        if old is None:
            adds.append(f"- **Adds:** {span(entry['term'])} ({entry['kind']}): {span(entry['definition'])}")
        else:
            changed.append(change_row(entry, old))
    removes = []
    for term in remove:
        old = find(term)
        if old is None:
            removes.append(f"- **Removes:** {span(term)}: not in the glossary at the base commit")
        else:
            removes.append(f"- **Removes:** {span(term)}: {span(old['definition'])}")
    return [GLOSSARY_HEADING, "", *adds, *changed, *removes]


def comment(record: dict, packages: list = (), glossary: list = ()) -> str:
    floor_ = record["layers"]["floor"]
    judgement = record["layers"]["judgement"]
    lines = [
        "### Plan approved without a human",
        "",
        "mintswarm's plan-approval decision approved the plan for this issue without a human.",
        "",
        f"- **Mode:** `{record['mode']}`, base commit `{record['subject']['base']['commit']}`",
        f"- **Floor:** {floor_line(floor_)}",
        *packages,
        *assessment_rows(record),
        "",
        *glossary,
        "",
        "**To veto:** a trusted author comments on this issue with `veto` as the first line. "
        "Until implement finishes, a veto cancels the job and returns the issue to awaiting plan approval; "
        "after that, it is a rejection at PR approval.",
        "",
        "PR approval stays with a human in every mode.",
    ]
    return "\n".join(lines) + "\n"


def assessment_rows(record: dict) -> list:
    """The judgement rows and the Assessment row of the auto-approval comment; with a not-run judgement, one
    Assessment row saying so."""
    judgement = record["layers"]["judgement"]
    if judgement["status"] == "not-run":
        return [f"- **Assessment:** not run: mode `{record['mode']}` approves on a clean floor alone."]
    return [
        *judgement_rows(judgement, record["min_confidence"]),
        f"- **Assessment:** {span(judgement['artifact'])}, judged by "
        f"{span(judgement['harness'])} with {span(judgement['model'])}",
    ]


def footprint_brief(footprint) -> str:
    if footprint is None:
        return "not readable (a `footprint` hit)"
    return (
        f"{len(footprint['files'])} files ({len(footprint['new_files'])} new), "
        f"about {footprint['estimated_lines']} lines, "
        f"{len(footprint['new_dependencies'])} declared packages"
    )


def problems_line(layer: dict) -> str:
    return "; ".join(layer["problems"])  # fixed strings from this script


def shadow_comment(record: dict, footprint, packages: list = ()) -> str:
    floor_ = record["layers"]["floor"]
    judgement = record["layers"]["judgement"]
    subject = record["subject"]
    configured = (
        "as configured"
        if judgement["as_configured"]
        else (
            f"not as configured: expected {span(judgement['expected']['harness'])} "
            f"with {span(judgement['expected']['model'])}"
        )
    )
    assess = (
        f"{span(judgement['harness'])} with {span(judgement['model'])}, {configured}; "
        f"artifact {span(judgement['artifact'])}"
    )
    if floor_["status"] == "usable":
        clean = [r["rule"] for r in floor_["rules"] if r["result"] == "clean"]
        floor_detail = (
            f"{floor_line(floor_)} (`floor.py` exit {0 if floor_['verdict'] == 'clean' else 1}); "
            f"clean: {', '.join(f'`{rule}`' for rule in clean) or 'none'}"
        )
        if floor_["not_evaluated"]:
            floor_detail += f"; not evaluated: {', '.join(f'`{rule}`' for rule in floor_['not_evaluated'])}"
    else:
        floor_detail = f"unusable: {problems_line(floor_)}"
    suffix = f": {problems_line(judgement)}" if judgement["status"] != "usable" else ""
    lines = [
        "### Shadow record: plan approval",
        "",
        "Mode `shadow`: this plan goes to the maintainer. Below is what plan approval judged, for comparison "
        "with the maintainer's decision.",
        "",
        f"- **Plan:** {span(subject['plan']['path'])}, sha256 `{subject['plan']['sha256']}`; "
        f"footprint: {footprint_brief(footprint)}",
        f"- **Assess:** stage `assess`, {assess}",
        *judgement_rows(judgement, record["min_confidence"], suffix),
        f"- **Floor:** at base commit `{subject['base']['commit']}` (`--base` {span(subject['base']['ref'])}): "
        f"{floor_detail}",
        *packages,
        f"- **Would-be decision:** `{record['judged_decision']}` (`judged_decision`)",
        f"- **Decision:** `{record['decision']}`",
        "- **Maintainer decision:** pending",
    ]
    return "\n".join(lines) + "\n"


# --- record --------------------------------------------------------------


def remove(path) -> None:
    """Delete a file if it exists; raises OSError when it cannot."""
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass


def write_record(record: dict) -> None:
    try:
        RECORD.parent.mkdir(parents=True, exist_ok=True)
        fd, tmp = tempfile.mkstemp(prefix=".decision.", suffix=".json", dir=RECORD.parent)
    except OSError as exc:
        raise InputError(f"cannot write the record {RECORD}: {exc}") from exc
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as out:
            out.write(json.dumps(record, indent=2, ensure_ascii=False) + "\n")
        os.replace(tmp, RECORD)
    except BaseException as exc:
        try:
            remove(tmp)
        except OSError:
            pass
        if isinstance(exc, OSError):
            raise InputError(f"cannot write the record {RECORD}: {exc}") from exc
        raise


def check_mode(mode: str, args: dict) -> None:
    """Unusable input when the mode runs no decision (human), or when the assessment is given under
    dangerously-auto or missing under shadow and judged."""
    if mode == "human":
        raise InputError(floor.HUMAN_REFUSED)
    given = args["assessment"] is not None
    if mode == "dangerously-auto" and given:
        raise InputError(ASSESSMENT_REFUSED)
    if mode != "dangerously-auto" and not given:
        raise InputError(f"mode {mode} needs the assessment")


def run(argv: list) -> int:
    try:
        remove(RECORD)
    except OSError as exc:
        raise InputError(f"cannot delete the stale record {RECORD}: {exc}") from exc
    args = parse_args(argv)
    try:
        with floor.job_object_store({"base": args["base"]}) as (store, commits):
            commit = commits["base"]
            plan = floor.read_plan(args["plan"])
            config, cfg = floor.prepare(commit, args["components"], plan, git_dir=store)
            check_mode(cfg["mode"], args)
            issue = floor.read_document(args["issue_document"], "issue document")
            analysis = floor.read_document(args["analysis"], "analysis")
            screen = None if args["screen"] is None else floor.read_document(args["screen"], "screen record")
            analysis_record = floor.read_record(args["analysis"])
            plan_record = floor.read_record(args["plan"])
            rules, skipped, footprint = floor_rules(
                plan, issue, analysis, args["components"], cfg, commit, store, screen, analysis_record, plan_record
            )
            glossary = glossary_files(commit, store)
    except floor.InputError as exc:
        raise InputError(str(exc)) from exc
    mode = cfg["mode"]
    plan_sha = sha256(plan)
    documents = {
        "issue_document": sha256(issue),
        "analysis": sha256(analysis),
        "screen": None if screen is None else sha256(screen),
    }

    floor_ = floor_layer(plan_sha, commit, args["components"], mode, documents, (rules, skipped))
    if mode == "dangerously-auto":
        judgement = not_run_layer(expected_judge(config))
    else:
        judgement = judgement_layer(args, expected_judge(config))
    judged, decision, reasons = decide(mode, cfg["min_confidence"], floor_, judgement)
    record = {
        "tool": TOOL,
        "version": VERSION,
        "approval": "plan",
        "subject": {
            "issue": args["issue"],
            "components": args["components"],
            "plan": {"path": args["plan"], "sha256": plan_sha},
            "base": {"ref": args["base"], "commit": commit},
        },
        "mode": mode,
        "min_confidence": cfg["min_confidence"],
        "layers": {"floor": floor_, "judgement": judgement},
        "judged_decision": judged,
        "decision": decision,
        "reasons": reasons,
    }
    packages = package_rows(None if screen is None else screen.decode("utf-8"), footprint)
    if decision == "auto":
        text = comment(record, packages, glossary_part(plan, glossary))
    elif mode == "shadow":
        text = shadow_comment(record, footprint, packages)
    else:
        text = None
    write_record(record)
    for warning in floor.mode_warnings(config):
        print(f"warning: {warning}", file=sys.stderr)
    if judgement["status"] == "usable":
        judged_as = f"{judgement['band']} {judgement['confidence']}"
    elif judgement["status"] == "not-run":
        judged_as = "not run"
    else:
        judged_as = "unusable"
    print(
        f"decision: {decision} (mode {mode}, floor {floor_result(floor_)}, " f"judgement {judged_as}, judged {judged})",
        file=sys.stderr,
    )
    if text is not None:
        sys.stdout.write(text)
        sys.stdout.flush()
    return 0 if decision == "auto" else 1


def main(argv: list) -> int:
    global floor
    try:
        floor = load_floor()
        return run(argv)
    except InputError as exc:
        print(f"decision.py: {exc}", file=sys.stderr)
        return 2
    except Exception as exc:  # a crash must never read as a decision
        try:
            remove(RECORD)
        except Exception:  # the handler itself must always end in exit 2
            pass
        message = " ".join(str(exc).split())
        print(f"decision.py: unexpected error: {type(exc).__name__}: {message}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
