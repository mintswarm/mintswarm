#!/usr/bin/env python3
"""The fail-closed checks the judged session skills run before they act.

    preconditions.py plan --record F --plan F --analysis F --assessment F --base SHA --qa F --keeper LOGIN --bee LOGIN --cutover TIME --protected F --gates F [--experimental F]
    preconditions.py verdicts --record F --plan F --assessment F --base SHA --protected F --gates F [--experimental F]
    preconditions.py verdicts --decomposition F --assessment F
    preconditions.py verdicts --record F --landing F --head SHA --paths F --protected F --waived F [--experimental F]
    preconditions.py experimental --plan F --folders F --paths F
    preconditions.py decomposition --decomposition F --assessment F --floor-exit N
    preconditions.py identities

The msw-judged-land skill owns this file; msw-judged-plan and msw-judged-decomposition call it
from here, so the policy has one copy, msw-record-approval and msw-land read the keeper's
login from its `identities`, and msw-landing-pre holds a diff to its plan's experimental
exemption with `experimental`. Landing is not checked here: msw-judged-land runs
`mintswarm-server tool land --judged`, which reads its policy from the base config.

Each subcommand exits 0 with what its caller needs on stdout; 1 with one `refused: <code>` line
and a human message on stderr; 2 with `refused: usage`. Any input it cannot read refuses
`unreadable-input`. The code is the contract: callers and tests match only the code, never the
message.

The policy is the maintainer's standing judged-80 policy: threshold 80, the hard triggers
`credentials`, `not-revertible` and `weakens-safeguard` each waived on a safe verdict, and every
plan floor hit refuses, `external-steps` among them, but for `blocking-questions`:
a `blocking-questions` hit counts as answered when a Q&A record holds the exact text
of every `must_decide` and `recommended` question the hit's reasons name, the full text taken from
the analysis or the plan (its result record, else its frontmatter), never the floor's cut reason.
A protected path or a waived trigger the judge lists needs a safe verdict in the judge's `safety_verdicts`: a `safe` entry names it and no
`unsafe` entry does. A path is protected when a glob of `pipeline.landing.protected_paths` in the base
config, which the caller writes to the `--protected` file one per line, matches it case-insensitively
by the plan floor's glob, read through `tool verdict-subjects protected`; those are the files the judged
paths run or trust. A gate change of a plan needs a safe verdict in the same way: each entry of the
footprint's `gate_changes`, and, with or without an entry, each declared path that is the config or that
a command of `pipeline.gates.run` names, read as the plan floor's gate words through `tool verdict-subjects
gate-words` from the base config's `pipeline.gates`, which the caller writes to the `--gates` file as JSON. Any `unsafe` entry refuses `unsafe-verdict`, before an uncovered subject refuses
`missing-verdict`. An unusable judgement gives no verdict and lists no trigger.
A landing document also holds the judge's `steer_verdicts`, one on each steer the landing record lists under
`inputs.steers`, and its codes come in this order: `missing-verdict` when a `not_followed` names a steer that is
not `trusted` or a URL the record does not list, so that such a request never returns the work; `unsafe-verdict`
for an `unsafe` safety verdict or a `not_followed` on a trusted person's steer; and `missing-verdict` for a steer
without a verdict, any other verdict on a URL the record does not list, and an uncovered path or trigger. A
`for_a_person` on a listed steer refuses nothing here: the keeper refuses the landing on it.
No waiver covers a `duplicate` or `contradicts` row in a plan's or a decomposition's
`related` list, whether or not a question names it: such a row goes to a person in every
mode, and refuses `related-stop`.

The experimental exemption: a plan whose every footprint path (`files`, `new_files` and the
manifests of `new_dependencies`) lies in a folder of `pipeline.experimental_folders` needs no
person's approval. The caller writes the folders of the base config to the `--experimental` file,
one per line; without the file, or with none in it, no plan is exempt. For an exempt plan the
judgement is ignored, an unusable one included, and so is every floor rule but `footprint`,
`external-steps` and `blocking-questions`: the floor layer must be usable and hold a result for each
of the three, an answered `blocking-questions` hit is the only hit that passes, and every other check
above still counts. A protected path still needs its safe verdict: for an exempt plan or PR only the
safety verdicts that name a protected path count, and no waived trigger or gate change needs one; every
steer verdict still counts. `plan` then prints `experimental exemption`, and nothing for any other plan it
passes. `experimental` refuses `plan-exemption-lost` when every footprint path of the plan lies in a
folder of `--folders` and a path of `--paths`, the diff's, does not. A `--paths` file holds the paths
as `git diff -z` writes them, unquoted and each ended by a NUL, as a path may hold any other character.

`plan` checks the plan approval
decision record against the plan, the job base, the assessment and its verdicts, the plan's related
list and the issue's comments. `verdicts` makes the verdict check alone and approves nothing: on a plan's
footprint and gate changes, with the decision record bound to the plan, the base and the assessment; on the waived triggers
the assessment of a decomposition lists; or on the
`--paths` a PR changes, with the landing decision record bound to the landing document and
the landing head, and the waived triggers of the `--waived` file. `decomposition` checks
that no safety verdict of the decomposition's assessment is unsafe and that each waived trigger it
lists has a safe one, then the decomposition's related list, the assessment's envelope, the
`envelope` of its frontmatter read through `tool frontmatter show` (an absent or null `hard_triggers` read as empty), and the decomposition
floor's exit. A related list is read from the document's frontmatter through `tool frontmatter
show`; a frontmatter the tool refuses, or a list it cannot read, refuses `unreadable-input`. `identities` prints
the bee's login, the keeper's login and the bee cut-over, as `tool identities` prints them.

Every `mintswarm-runner tool` this file runs goes through one helper, `runner`: `$MSW_RUST_BIN tool ...` when
MSW_RUST_BIN is set, else runner-at-base.sh of this checkout with `--head origin/<work branch>`, so the binary
is built at the work branch's tip, whatever a job's fork point; the work branch is MSW_WORK_BRANCH, or what
`project-setup.py work-branch` beside runner-at-base.sh prints when it is unset. A tool that cannot run or
fails, and a work branch that cannot be read, refuse `unreadable-input`.
"""

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parents[3]
PROJECT_SETUP = ROOT / ".mintswarm/dogfood/project-setup.py"
RUNNER_AT_BASE = ROOT / ".mintswarm/dogfood/runner-at-base.sh"

CODES = (
    # record and binding
    "record-tool",
    "digest-mismatch",
    "base-mismatch",
    # floor and judgement
    "floor-hit",
    "floor-failed",
    "low-confidence",
    "hard-trigger",
    # safety verdicts
    "unsafe-verdict",
    "missing-verdict",
    # changes
    "plan-exemption-lost",
    # plan Q&A
    "unanswered-question",
    # related list
    "related-stop",
    # input
    "unreadable-input",
    "usage",
)

# The maintainer's standing judged-80 policy; a waived trigger needs a safe verdict. The triggers are
# those of `pipeline.landing.waived_hard_triggers` in `.mintswarm/config.yaml`.
THRESHOLD = 80
WAIVED_TRIGGERS = ("credentials", "not-revertible", "weakens-safeguard")
# The plan floor rules that still count for a plan in experimental folders only.
EXEMPT_FLOOR_RULES = ("footprint", "external-steps", "blocking-questions")
PLAN_TOOL = "mintswarm-approval-decision"
PLAN_VERSIONS = (5,)
STEER = "<!-- mintswarm: steer -->"
# The relations that stop an item at its first approval: a person decides them in every mode.
STOP_RELATIONS = ("duplicate", "contradicts")
QUESTION = re.compile(r"(analysis|plan): blocking question \((must_decide|recommended)\): (.+)")
# The floor cuts the question text in its reasons to this many characters (plan-approval/floor.py).
REASON_LIMIT = 200


class Refusal(Exception):
    def __init__(self, code: str, message: str):
        assert code in CODES, code
        super().__init__(message)
        self.code = code


def refuse(code: str, message: str):
    raise Refusal(code, message)


def strict_json(path: str):
    """The JSON in PATH, refusing duplicate keys, NaN and Infinity."""

    def pairs(items):
        keys = [k for k, _ in items]
        if len(keys) != len(set(keys)):
            raise ValueError("duplicate key")
        return dict(items)

    def constant(name):
        raise ValueError(f"not JSON: {name}")

    return json.loads(Path(path).read_text(encoding="utf-8"), object_pairs_hook=pairs, parse_constant=constant)


def lines(path: str) -> list:
    """The lines of PATH that are not empty."""
    return [line for line in Path(path).read_text(encoding="utf-8").splitlines() if line]


def changed_paths(path: str) -> list:
    """The paths in PATH, each ended by a NUL, the only character a path cannot hold. A list that does
    not end in one was cut short or is of another form, and raises ValueError, which refuses `unreadable-input`."""
    text = Path(path).read_bytes().decode("utf-8")
    if text and not text.endswith("\0"):
        raise ValueError(f"{path} is not a list of NUL-ended paths")
    return [name for name in text.split("\0") if name]


def only_experimental(folders: list, paths: list) -> bool:
    """Whether there is a path and each lies strictly under one of the folders, compared by segment
    and by case. A path with an empty, `.` or `..` segment lies under none."""

    def inside(path: str) -> bool:
        plain = not any(segment in ("", ".", "..") for segment in path.split("/"))
        return plain and any(path.startswith(f"{folder}/") for folder in folders)

    return bool(paths) and all(inside(path) for path in paths)


def protected_globs(path: str) -> list:
    """The protected globs in PATH, one per line; a file that holds none raises ValueError, which
    refuses `unreadable-input`."""
    globs = lines(path)
    if not globs:
        raise ValueError(f"{path} holds no protected glob")
    return globs


def experimental_folders(args: dict) -> list:
    """The folders in the `--experimental` file, none without it."""
    return lines(args["--experimental"]) if "--experimental" in args else []


def usable_verdicts(verdicts) -> list:
    """The `safety_verdicts` of a judge, none when absent or null; any other shape raises ValueError,
    which refuses `unreadable-input`."""
    verdicts = [] if verdicts is None else verdicts
    for entry in verdicts if isinstance(verdicts, list) else [None]:
        subjects = entry.get("subjects") if isinstance(entry, dict) else None
        if (
            not isinstance(subjects, list)
            or not subjects
            or not all(isinstance(subject, str) for subject in subjects)
            or entry.get("result") not in ("safe", "unsafe")
        ):
            raise ValueError(f"a safety verdict is not usable: {entry!r}")
    return verdicts


class Steers(NamedTuple):
    """What a landing judge's steer verdicts leave open, each list of texts."""

    # A `not_followed` that may return no work: on an untrusted author's steer or an unlisted URL.
    barred: list = []
    # A `not_followed` on a trusted person's steer, which returns the work.
    unfollowed: list = []
    # The URL of each listed steer without a verdict, and of each other verdict on an unlisted URL.
    missing: list = []


def check_steers(steers, verdicts, usable: bool) -> Steers:
    """What `verdicts`, the judge's `steer_verdicts`, leave open of `steers`, the record's `inputs.steers`.
    Each is none when absent or null; any other shape raises ValueError, which refuses
    `unreadable-input`. With an unusable judgement each URL either list names is missing."""
    steers = [] if steers is None else steers
    verdicts = [] if verdicts is None else verdicts
    for entry in steers if isinstance(steers, list) else [None]:
        if not isinstance(entry, dict) or not isinstance(entry.get("url"), str):
            raise ValueError(f"a steer of the landing record is not usable: {entry!r}")
    for entry in verdicts if isinstance(verdicts, list) else [None]:
        if (
            not isinstance(entry, dict)
            or not isinstance(entry.get("steer"), str)
            or entry.get("result") not in ("followed", "not_followed", "for_a_person")
        ):
            raise ValueError(f"a steer verdict is not usable: {entry!r}")
    trusted = {entry["url"]: entry.get("trusted") is True for entry in steers}
    if not usable:
        return Steers(missing=list(dict.fromkeys([*trusted, *(entry["steer"] for entry in verdicts)])))
    refused = [entry for entry in verdicts if entry["result"] == "not_followed"]
    answered = {entry["steer"] for entry in verdicts}
    unlisted = [e["steer"] for e in verdicts if e["steer"] not in trusted and e["result"] != "not_followed"]
    return Steers(
        barred=[entry["steer"] for entry in refused if not trusted.get(entry["steer"])],
        unfollowed=[f"{e['steer']}: {e.get('evidence')}" for e in refused if trusted.get(e["steer"])],
        missing=[url for url in trusted if url not in answered] + unlisted,
    )


def check_verdicts(subjects: list, verdicts: list, what: str, steers: Steers = Steers()):
    """No `unsafe` verdict, then a `safe` one on each of `subjects`; with the `steers` of a landing, in the
    order of the docstring. A `missing-verdict` names all that is missing, as the judge runs only once more."""
    safe = {subject for entry in verdicts for subject in entry["subjects"]}
    missing = [subject for subject in subjects if subject not in safe]
    lacking = []
    if steers.barred:
        lacking.append(
            f"the judge answers not_followed on: {', '.join(steers.barred)}, which no listed steer of a trusted "
            "person has: an untrusted person's steer gets for_a_person, and a URL that is not listed no entry"
        )
    if missing:
        lacking.append(f"the judge gives no safety verdict for {what} on: {', '.join(missing)}")
    if steers.missing:
        lacking.append(
            f"the judge gives no usable steer verdict on: {', '.join(steers.missing)}; each listed steer needs one, "
            "and any other URL none"
        )
    if steers.barred:
        refuse("missing-verdict", "; ".join(lacking))
    unsafe = [entry for entry in verdicts if entry["result"] == "unsafe"]
    found = [f"{', '.join(entry['subjects'])}: {entry.get('reason')}" for entry in unsafe]
    returned = [f"the judge finds {what} unsafe: {'; '.join(found)}"] if found else []
    if steers.unfollowed:
        returned.append(f"the judge finds steers {what} does not follow: {'; '.join(steers.unfollowed)}")
    if returned:
        refuse("unsafe-verdict", "; ".join(returned))
    if lacking:
        refuse("missing-verdict", "; ".join(lacking))


def check_protected(
    paths: list, globs: list, others: list, verdicts: list, what: str, exempt: bool, steers: Steers = Steers()
):
    """No `unsafe` verdict, then a `safe` one on each of `paths` a glob of `globs` matches and on each
    of `others`, every other subject: the waived triggers the judge lists and the gate changes of a
    plan. When `exempt` by the experimental exemption, only the protected paths and the safety verdicts
    that name one count, beside `steers`."""
    hits = protected_hits(globs, paths)
    if exempt:
        others = []
        verdicts = [entry for entry in verdicts if set(entry["subjects"]) & set(hits)]
    check_verdicts(list(dict.fromkeys(hits + others)), verdicts, what, steers)


def protected_hits(globs: list, paths: list) -> list:
    """The `paths` a glob of `globs` matches, each once, as `tool verdict-subjects protected` reads them."""
    with tempfile.TemporaryDirectory(prefix="msw-preconditions-") as scratch:
        globs_file, paths_file = Path(scratch, "globs"), Path(scratch, "paths.json")
        globs_file.write_text("".join(f"{glob}\n" for glob in globs), encoding="utf-8")
        paths_file.write_text(json.dumps(paths), encoding="utf-8")
        hits = run_tool("verdict-subjects", "protected", "--globs", str(globs_file), "--paths", str(paths_file))
    hits = json.loads(hits)
    if not isinstance(hits, list) or not all(isinstance(hit, str) for hit in hits):
        raise ValueError("tool verdict-subjects protected printed no list of paths")
    return hits


def entry_subject(entry: str, declared: list) -> str:
    """The subject of a `gate_changes` entry among the `declared` paths, by the rule on an entry's subject
    under "Safety verdicts" of the assess stage."""
    text = entry.strip(" `'\"")
    starts = [p for p in declared if re.match(re.escape(p) + r"(?![\w./-])", text, re.IGNORECASE)]
    if starts:
        return max(starts, key=len)
    return text.partition(":")[0].strip(" `'\"") or text


def gate_changes(footprint: dict, path: str) -> list:
    """The subjects of the footprint's gate changes: each `gate_changes` entry's, and each declared path
    that is the config or a word of the gate commands in PATH, compared without regard to case."""
    words = json.loads(run_tool("verdict-subjects", "gate-words", "--gates", str(Path(path).resolve())))
    if not isinstance(words, list) or not all(isinstance(word, str) for word in words):
        raise ValueError("tool verdict-subjects gate-words printed no list of words")
    named = {word.casefold() for word in words}
    declared = declared_paths(footprint)
    entries = [entry_subject(entry, declared) for entry in footprint.get("gate_changes") or []]
    return entries + [p for p in declared if p.casefold() in named]


def sha256(path: str) -> str:
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def judge_layer(rec: dict) -> dict:
    layer = rec["layers"]["judgement"]
    if not isinstance(layer, dict):
        raise ValueError("the record has no judgement layer")
    return layer


def listed_waived(layer: dict, waived) -> list:
    """The waived triggers a usable judgement layer lists."""
    return [t for t in layer.get("hard_triggers") or [] if t in waived]


def check_plan_verdicts(args: dict, rec: dict):
    """The record bound to the plan, the base and the assessment, then `check_protected` on the
    plan's footprint and its gate changes."""
    if rec["subject"]["plan"]["sha256"] != sha256(args["--plan"]):
        refuse("digest-mismatch", "the decision record was made for another plan")
    if rec["subject"]["base"]["commit"] != args["--base"]:
        refuse(
            "base-mismatch", f"the decision record read the base {rec['subject']['base']['commit']}, not the job base"
        )
    layer = judge_layer(rec)
    usable = layer.get("status") == "usable"
    if (usable or layer.get("sha256")) and layer.get("sha256") != sha256(args["--assessment"]):
        refuse("digest-mismatch", "the decision record was made from another assessment")
    triggers, verdicts = [], []
    if usable:
        triggers = listed_waived(layer, WAIVED_TRIGGERS)
        verdicts = usable_verdicts(shown_frontmatter(args["--assessment"]).get("safety_verdicts"))
    footprint = footprint_of(args["--plan"])
    others = triggers + gate_changes(footprint, args["--gates"])
    exempt = exempt_plan(args["--plan"], experimental_folders(args))
    globs = protected_globs(args["--protected"])
    check_protected(footprint_files(footprint), globs, others, verdicts, "the plan", exempt)


def check_landing_verdicts(args: dict, rec: dict):
    """The record bound to the landing document and the head, then `check_protected` on the changed
    paths and `check_steers` on the recorded steers, with the verdicts the record carries."""
    layer = judge_layer(rec)
    if layer.get("sha256") != sha256(args["--landing"]) or rec["subject"]["head"]["commit"] != args["--head"]:
        refuse(
            "digest-mismatch",
            "the landing record was made from another landing document or at another head: run msw-landing-post",
        )
    triggers, verdicts = [], []
    usable = layer.get("status") == "usable"
    if usable:
        triggers = listed_waived(layer, lines(args["--waived"]))
        verdicts = usable_verdicts(layer.get("safety_verdicts"))
    steers = check_steers((rec.get("inputs") or {}).get("steers"), layer.get("steer_verdicts"), usable)
    paths = changed_paths(args["--paths"])
    exempt = only_experimental(experimental_folders(args), paths)
    check_protected(paths, protected_globs(args["--protected"]), triggers, verdicts, "the change", exempt, steers)


def check_decomposition_verdicts(shown: dict):
    """`check_verdicts` on the waived triggers the assessment's envelope lists, with `shown` its frontmatter."""
    if not isinstance(shown.get("envelope"), dict):
        raise ValueError("the assessment has no envelope")
    triggers = listed_waived(shown["envelope"], WAIVED_TRIGGERS)
    check_verdicts(triggers, usable_verdicts(shown.get("safety_verdicts")), "the decomposition")


def verdicts(args: dict) -> str:
    if "--landing" in args:
        check_landing_verdicts(args, strict_json(args["--record"]))
    elif "--decomposition" in args:
        check_decomposition_verdicts(shown_frontmatter(args["--assessment"]))
    else:
        check_plan_verdicts(args, record(args["--record"], PLAN_TOOL, PLAN_VERSIONS))
    return ""


def check_judgement(layer, need_status: bool = True):
    """A usable judgement with an integer confidence of at least THRESHOLD and only waived triggers."""
    if not isinstance(layer, dict) or (need_status and layer.get("status") != "usable"):
        refuse("low-confidence", "the judgement is not usable, so it has no confidence")
    confidence = layer.get("confidence")
    if type(confidence) is not int or confidence < THRESHOLD:
        refuse("low-confidence", f"confidence {confidence!r} is below the threshold {THRESHOLD}")
    triggers = layer.get("hard_triggers")
    if not isinstance(triggers, list) or not all(isinstance(t, str) for t in triggers):
        refuse("hard-trigger", "the judgement's hard triggers are not a list of names")
    unwaived = [t for t in triggers if t not in WAIVED_TRIGGERS]
    if unwaived:
        refuse("hard-trigger", f"hard triggers outside the waived {WAIVED_TRIGGERS}: {', '.join(unwaived)}")


def floor_hits(layer, exempt: bool = False) -> list:
    """The hit rules of a usable floor layer; refuses floor-hit for an unusable one. For an exempt
    plan only EXEMPT_FLOOR_RULES count, and one without a result refuses floor-hit."""
    if not isinstance(layer, dict) or layer.get("status") != "usable":
        refuse("floor-hit", "the floor layer is not usable")
    skipped = layer.get("not_evaluated") or []
    if exempt:
        skipped = [rule for rule in EXEMPT_FLOOR_RULES if rule in skipped]
    if skipped:
        refuse("floor-hit", f"floor rules not evaluated: {skipped}")
    rules = layer.get("rules")
    if not isinstance(rules, list) or not rules:
        refuse("floor-hit", "the floor layer has no rules")
    if exempt:
        rules = [rule for rule in rules if isinstance(rule, dict) and rule.get("rule") in EXEMPT_FLOOR_RULES]
        missing = [name for name in EXEMPT_FLOOR_RULES if name not in [rule["rule"] for rule in rules]]
        if missing:
            refuse("floor-hit", f"floor rules without a result: {', '.join(missing)}")
    hits = []
    for rule in rules:
        if not isinstance(rule, dict) or rule.get("result") not in ("hit", "clean"):
            refuse("floor-hit", f"a floor rule has no usable result: {rule!r}")
        if rule["result"] == "hit":
            hits.append(rule.get("rule"))
    return hits


def record(path: str, tool: str, versions: tuple) -> dict:
    data = strict_json(path)
    if not isinstance(data, dict) or data.get("tool") != tool or data.get("version") not in versions:
        refuse("record-tool", f"{path} is not a {tool} record of version {versions}")
    return data


def flat(text: str) -> str:
    """Text on one line, its runs of whitespace one space, as the floor writes it in its reasons."""
    return " ".join(text.split())


def work_branch() -> str:
    """MSW_WORK_BRANCH, or the work branch `project-setup.py work-branch` prints when it is unset; ValueError
    when it gives none, which refuses `unreadable-input`."""
    branch = os.environ.get("MSW_WORK_BRANCH", "")
    if branch:
        return branch
    shown = subprocess.run([sys.executable, "-I", str(PROJECT_SETUP), "work-branch"], capture_output=True, cwd=ROOT)
    branch = shown.stdout.decode("utf-8", "replace").strip()
    if shown.returncode != 0 or not branch or "\n" in branch:
        raise ValueError("project-setup.py work-branch gives no work branch")
    return branch


def runner(*args: str) -> list:
    """The command line of `mintswarm-runner tool ARGS`: $MSW_RUST_BIN when set, else runner-at-base.sh of
    this checkout, built at the work branch's tip."""
    binary = os.environ.get("MSW_RUST_BIN", "")
    if binary:
        return [binary, "tool", *args]
    return ["bash", str(RUNNER_AT_BASE), "--head", f"origin/{work_branch()}", *args]


def run_tool(*args: str) -> str:
    """The stdout of `mintswarm-runner tool ARGS`; ValueError when it fails, which refuses `unreadable-input`."""
    shown = subprocess.run(runner(*args), capture_output=True)
    if shown.returncode != 0:
        raise ValueError(f"tool {args[0]} exited {shown.returncode}: {shown.stderr.decode('utf-8', 'replace').strip()}")
    return shown.stdout.decode("utf-8")


def document_questions(path: str) -> list:
    """The (kind, question) pairs of a document, as the floor reads them: from its result record beside it
    (`.md` replaced by `.result.json`) when there is one, else from its frontmatter through
    `tool frontmatter show`. A document whose questions cannot be read refuses `unanswered-question`."""
    name = Path(path).name
    record = Path(path).with_name((name[:-3] if name.endswith(".md") else name) + ".result.json")
    if record.exists():
        data = strict_json(str(record))
    else:
        try:
            shown = subprocess.run(runner("frontmatter", "show", path), capture_output=True)
        except (OSError, ValueError):
            refuse("unanswered-question", f"cannot read the questions of {path}")
        if shown.returncode != 0:
            refuse("unanswered-question", f"the frontmatter of {path} is not usable")
        data = json.loads(shown.stdout.decode("utf-8"))
    questions = data.get("questions") if isinstance(data, dict) else None
    pairs = []
    for question in questions or []:
        if not isinstance(question, dict) or not isinstance(question.get("question"), str):
            refuse("unanswered-question", f"a question of {path} is not usable")
        pairs.append((question.get("kind"), question["question"]))
    return pairs


def shown_frontmatter(path: str) -> dict:
    """The document's frontmatter, read through `tool frontmatter show`; one the tool refuses or that is not
    a mapping raises ValueError, which refuses `unreadable-input`."""
    try:
        shown = subprocess.run(runner("frontmatter", "show", path), capture_output=True)
    except OSError as exc:
        raise ValueError(f"cannot read the frontmatter of {path}") from exc
    if shown.returncode != 0:
        raise ValueError(f"the frontmatter of {path} is not usable")
    frontmatter = json.loads(shown.stdout.decode("utf-8"))
    if not isinstance(frontmatter, dict):
        raise ValueError(f"the frontmatter of {path} is not a mapping")
    return frontmatter


def related_stops(path: str) -> list:
    """The `duplicate` and `contradicts` rows of the document's related list, each as `<relation> <item>`; an
    absent or null list reads as empty. A list that is not one of objects raises ValueError, which refuses
    `unreadable-input`."""
    rows = shown_frontmatter(path).get("related") or []
    if not isinstance(rows, list) or not all(isinstance(row, dict) for row in rows):
        raise ValueError(f"the related list of {path} is not a list of rows")
    return [f"{row.get('relation')} {row.get('item')}" for row in rows if row.get("relation") in STOP_RELATIONS]


def check_related(path: str, what: str):
    stops = related_stops(path)
    if stops:
        refuse("related-stop", f"the {what}'s related list holds {', '.join(stops)}: a person decides it")


def plan_questions(layer, documents: dict) -> list:
    """The full text of every blocking question in the `blocking-questions` rule of a usable floor layer.

    The rule's reasons, `<what>: blocking question (<kind>): <text>`, decide which questions block; the
    text is the floor's, cut to REASON_LIMIT characters, so each question's full text comes from the
    document it names (`documents[what]`), read as the floor reads it. A reason of any other form, or one
    that no question of its document gives, refuses `unanswered-question`, so a document the floor could
    not read is never taken as answered.
    """
    read = {}
    found = []
    for rule in layer["rules"]:
        if rule.get("rule") != "blocking-questions":
            continue
        reasons = rule.get("reasons")
        if not isinstance(reasons, list):
            refuse("unanswered-question", "the blocking-questions rule has no reasons")
        for reason in reasons:
            match = QUESTION.fullmatch(reason) if isinstance(reason, str) else None
            if not match:
                refuse("unanswered-question", f"a blocking-questions reason is not a question: {reason!r}")
            what, kind, cut = match.groups()
            if what not in read:
                read[what] = document_questions(documents[what])
            full = [q for k, q in read[what] if k == kind and flat(q)[:REASON_LIMIT] == cut]
            if not full:
                refuse("unanswered-question", f"no question of the {what} gives the reason {reason!r}")
            found.extend(q for q in full if q not in found)
    return found


def comments(path: str) -> list:
    """The comments in PATH: one JSON array, or the arrays of `gh api --paginate --slurp`."""
    data = strict_json(path)
    if not isinstance(data, list):
        raise ValueError("comments are not a list")
    flat = []
    for item in data:
        flat.extend(item if isinstance(item, list) else [item])
    return flat


def qa_records(items: list, keeper: str, bee: str, cutover: str) -> list:
    """The bodies of the Q&A records: the steer marker as first line, by the keeper, or by the bee
    before the cut-over."""
    bodies = []
    for item in items:
        body = str(item.get("body") or "").replace("\r\n", "\n")
        author = str((item.get("user") or {}).get("login") or "").lower()
        if body.split("\n", 1)[0].strip() != STEER:
            continue
        if author == keeper.lower() or (author == bee.lower() and str(item.get("created_at") or "") < cutover):
            bodies.append(body)
    return bodies


def footprint_of(path: str) -> dict:
    """The plan's frontmatter footprint, read through `tool frontmatter show`."""
    footprint = shown_frontmatter(path).get("footprint")
    if not isinstance(footprint, dict):
        raise ValueError("the plan has no footprint")
    return footprint


def footprint_files(footprint: dict) -> list:
    """`files` and `new_files` of the footprint."""
    return list(footprint.get("files") or []) + list(footprint.get("new_files") or [])


def declared_paths(footprint: dict) -> list:
    """Every path the footprint names: its files and the manifests of its new dependencies."""
    return footprint_files(footprint) + [dep["manifest"] for dep in footprint.get("new_dependencies") or []]


def plan_paths(path: str) -> list:
    """The declared paths of the plan in PATH."""
    return declared_paths(footprint_of(path))


def exempt_plan(path: str, folders: list) -> bool:
    """Whether the experimental exemption covers the plan. One whose footprint does not read is not
    exempt, and is refused as any other."""
    if not folders:
        return False
    try:
        return only_experimental(folders, plan_paths(path))
    except (ValueError, TypeError, KeyError, AttributeError):
        return False


def plan(args: dict) -> str:
    rec = record(args["--record"], PLAN_TOOL, PLAN_VERSIONS)
    check_plan_verdicts(args, rec)
    check_related(args["--plan"], "plan")
    exempt = exempt_plan(args["--plan"], experimental_folders(args))
    for hit in floor_hits(rec["layers"]["floor"], exempt):
        if hit != "blocking-questions":
            refuse("floor-hit", f"plan floor hit: {hit}")
        questions = plan_questions(rec["layers"]["floor"], {"analysis": args["--analysis"], "plan": args["--plan"]})
        records = qa_records(comments(args["--qa"]), args["--keeper"], args["--bee"], args["--cutover"])
        open_ = [q for q in questions if not any(flat(q) in flat(body) for body in records)]
        if not questions or open_:
            refuse("unanswered-question", f"no Q&A record answers: {open_ or 'the blocking questions'}")
    if not exempt:
        check_judgement(rec["layers"]["judgement"])
    return "experimental exemption\n" if exempt else ""


def experimental(args: dict) -> str:
    folders = lines(args["--folders"])
    outside = [path for path in changed_paths(args["--paths"]) if not only_experimental(folders, [path])]
    if outside and only_experimental(folders, plan_paths(args["--plan"])):
        refuse(
            "plan-exemption-lost",
            "the plan was approved as wholly experimental and the diff leaves the experimental folders: "
            + ", ".join(outside),
        )
    return ""


def decomposition(args: dict) -> str:
    shown = shown_frontmatter(args["--assessment"])
    check_decomposition_verdicts(shown)
    envelope = shown["envelope"]
    check_judgement(dict(envelope, hard_triggers=envelope.get("hard_triggers") or []), need_status=False)
    check_related(args["--decomposition"], "decomposition")
    if args["--floor-exit"] != "0":
        refuse("floor-failed", f"the decomposition floor exited {args['--floor-exit']}")
    return ""


def identities(args: dict) -> str:
    """`tool identities`' three lines: the bee's login, the keeper's login and the bee cut-over."""
    lines = run_tool("identities").split("\n")
    if lines[-1:] == [""]:
        lines.pop()
    if len(lines) != 3 or not all(line.strip() for line in lines):
        raise ValueError("tool identities did not print three lines")
    return "".join(f"{line}\n" for line in lines)


class Usage(Exception):
    pass


# Each subcommand's forms: (required flags with values, optional flags with values, switches).
FORMS = {
    "plan": [
        (
            (
                "--record",
                "--plan",
                "--analysis",
                "--assessment",
                "--base",
                "--qa",
                "--keeper",
                "--bee",
                "--cutover",
                "--protected",
                "--gates",
            ),
            ("--experimental",),
            (),
        ),
    ],
    "verdicts": [
        (("--record", "--plan", "--assessment", "--base", "--protected", "--gates"), ("--experimental",), ()),
        (("--decomposition", "--assessment"), (), ()),
        (("--record", "--landing", "--head", "--paths", "--protected", "--waived"), ("--experimental",), ()),
    ],
    "experimental": [(("--plan", "--folders", "--paths"), (), ())],
    "decomposition": [(("--decomposition", "--assessment", "--floor-exit"), (), ())],
    "identities": [((), (), ())],
}
RUN = {
    "plan": plan,
    "verdicts": verdicts,
    "experimental": experimental,
    "decomposition": decomposition,
    "identities": identities,
}


def parse(argv: list) -> tuple:
    if not argv or argv[0] not in FORMS:
        raise Usage()
    command, rest = argv[0], argv[1:]
    for required, optional, switches in FORMS[command]:
        args, index, ok = {}, 0, True
        while index < len(rest) and ok:
            flag = rest[index]
            if flag in switches and flag not in args:
                args[flag] = True
                index += 1
            elif (flag in required or flag in optional) and flag not in args and index + 1 < len(rest):
                args[flag] = rest[index + 1]
                index += 2
            else:
                ok = False
        if ok and all(f in args for f in required) and all(s in args for s in switches):
            return command, args
    raise Usage()


def main(argv: list) -> int:
    try:
        command, args = parse(argv)
        sys.stdout.write(RUN[command](args))
        return 0
    except Usage:
        sys.stderr.write("refused: usage\n" + __doc__.split("\n\n")[1] + "\n")
        return 2
    except Refusal as refusal:
        sys.stderr.write(f"refused: {refusal.code}\n{refusal}\n")
        return 1
    except Exception as exc:  # every input this cannot read refuses
        sys.stderr.write(f"refused: unreadable-input\n{type(exc).__name__}: {exc}\n")
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
