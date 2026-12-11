#!/usr/bin/env python3
"""The fail-closed checks the judged and approval session skills run before they act.

    preconditions.py landing --record F [--record-only | --checks F --checks-exit N --changed F --head SHA]
    preconditions.py plan --record F --plan F --analysis F --base SHA --qa F --keeper LOGIN --bee LOGIN --cutover TIME
    preconditions.py approval --issue N --hand-set --sha SHA --watch F --watch-exit N
    preconditions.py approval --kind plan|design|decomposition --comment-json F --package-json F --owner LOGIN --permission P
    preconditions.py decomposition --decomposition F --assessment F --floor-exit N
    preconditions.py identities

The msw-judged-land skill owns this file; msw-judged-plan, msw-judged-land, msw-judged-decomposition
and msw-record-approval call it from here, so the policy has one copy.

Each subcommand exits 0 with what its caller needs on stdout; 1 with one `refused: <code>` line
and a human message on stderr; 2 with `refused: usage`. Any input it cannot read refuses
`unreadable-input`. The code is the contract: callers and tests match only the code, never the
message.

The policy is the maintainer's standing judged-80 policy: threshold 80, the `credentials` hard
trigger waived, and the floor rules `require-human-paths` and `require-human-components` waived;
for plans, a `blocking-questions` hit counts as answered when a Q&A record holds the exact text
of every `must_decide` and `recommended` question the hit's reasons name, the full text taken from
the analysis or the plan (its result record, else its frontmatter), never the floor's cut reason. No waiver covers a change to a PROTECTED path:
those are the files the judged paths run or trust, and every change to them goes to the
maintainer. No waiver covers a `duplicate` or `contradicts` row in a plan's or a decomposition's
`related` list either, whether or not a question names it: such a row goes to a person in every
mode, and refuses `related-stop`.

`landing` checks the landing decision record (`landing/decision.py`); `--record-only` checks it
alone, offline. The full form also binds the record to the PR head and requires green checks
(`bot-gh.sh pr checks --json bucket,name` and its exit status) and a non-empty changed-path list
(`git diff --no-renames --name-only`) with no protected path. `plan` checks the plan approval
decision record against the plan, the job base, the plan's related list and the issue's comments. `approval` checks a
tracker approval: for a plan set by hand, the `hand-set` line `watch-plan-approvals.py` printed,
with its exit 0 or 3 (lines printed, a fact not recorded) and any other exit refused;
for a plan, a design or a decomposition approved by comment, the cited comment against the issue
owner and the latest package, with `approve` (or, for a plan, `/approve-plan`) as its first line;
it prints the approver's login, the package URL and, for `--kind`, the package digest. `decomposition` checks
the decomposition's related list, the decomposition assessment's envelope, the `envelope` of its frontmatter read through
`tool frontmatter show` (an absent or null `hard_triggers` read as empty), and the decomposition
floor's exit. A related list is read from the document's frontmatter through `tool frontmatter
show`; a frontmatter the tool refuses, or a list it cannot read, refuses `unreadable-input`. `identities` prints
the bee's login, the keeper's login and the bee cut-over, loaded from the github scripts of the
checkout this file sits in.
"""

import hashlib
import importlib.util
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
ASSIGN_APPROVERS = ROOT / ".mintswarm/dogfood/github/assign-approvers.py"
WATCH_PLAN_APPROVALS = ROOT / ".mintswarm/dogfood/github/watch-plan-approvals.py"
ANCESTOR_DECISIONS = ROOT / ".mintswarm/dogfood/github/ancestor-decisions.py"

CODES = (
    # record and binding
    "record-tool",
    "head-mismatch",
    "digest-mismatch",
    "base-mismatch",
    # floor and judgement
    "floor-hit",
    "floor-failed",
    "low-confidence",
    "hard-trigger",
    # checks and changes
    "checks-not-green",
    "no-changes",
    "protected-path",
    # plan Q&A
    "unanswered-question",
    # related list
    "related-stop",
    # approvals
    "watcher-failed",
    "no-approval-line",
    "approver-not-owner",
    "approver-bot",
    "approver-no-write",
    "comment-edited",
    "comment-before-package",
    "not-approve",
    # input
    "unreadable-input",
    "usage",
)

# The maintainer's standing judged-80 policy.
THRESHOLD = 80
WAIVED_TRIGGERS = ("credentials",)
WAIVED_FLOOR_RULES = ("require-human-paths", "require-human-components")
# The files the judged paths run or trust: an entry ending in `/` protects everything under it.
PROTECTED = (
    # skills and config
    ".claude/skills/",
    ".claude/settings.json",
    ".mintswarm/config.yaml",
    # judges' instructions
    ".mintswarm/stages.md",
    ".mintswarm/stages/",
    ".claude/agents/",
    ".mintswarm/dogfood/render-agents.py",
    # floors, decisions and what they read
    ".mintswarm/dogfood/landing/",
    ".mintswarm/dogfood/plan-approval/",
    ".mintswarm/dogfood/decomposition-approval/",
    ".mintswarm/dogfood/dependencies/",
    ".mintswarm/dogfood/save-output.py",
    # dogfood tooling
    ".mintswarm/dogfood/runner-at-base.sh",
    ".mintswarm/dogfood/project-setup.py",
    ".mintswarm/dogfood/project-setup.yaml",
    # keeper, bee and approval scripts
    # the keeper's land operation and what it trusts: its token kinds and the permission sets
    # they mint (the merge's among them), the keeper and bee config checks, GitHub reads, thread
    # writes and the squash merge, and the subcommand's argument wiring
    "crates/core/src/keeper/",
    "crates/core/src/tracker/github.rs",
    "crates/core/src/mint.rs",
    "crates/core/src/watch/trust.rs",
    "crates/github/src/token.rs",
    "crates/github/src/pulls.rs",
    "crates/github/src/reads.rs",
    "crates/github/src/pull_writes.rs",
    "crates/github/src/merges.rs",
    "crates/server/src/land.rs",
    "crates/server/src/main.rs",
    ".mintswarm/dogfood/github/keeper-gh.sh",
    ".mintswarm/dogfood/github/bot-gh.sh",
    ".mintswarm/dogfood/github/common.sh",
    ".mintswarm/dogfood/github/key-store.sh",
    ".mintswarm/dogfood/github/assign-approvers.py",
    ".mintswarm/dogfood/github/watch-plan-approvals.py",
    ".mintswarm/dogfood/github/ancestor-decisions.py",
    ".mintswarm/dogfood/github/reclassify.py",
    # repository and agent instructions
    ".github/CODEOWNERS",
    ".github/workflows/",
    "AGENTS.md",
    "CLAUDE.md",
)
LANDING_TOOL = "mintswarm-landing-decision"
LANDING_VERSIONS = (5,)
PLAN_TOOL = "mintswarm-approval-decision"
PLAN_VERSIONS = (5,)
STEER = "<!-- mintswarm: steer -->"
SHA = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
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


def protected(path: str) -> bool:
    return any(path == entry or (entry.endswith("/") and path.startswith(entry)) for entry in PROTECTED)


def check_protected(paths: list, what: str):
    hits = [p for p in paths if protected(p)]
    if hits:
        refuse(
            "protected-path", f"{what} touches protected paths, which always go to the maintainer: {', '.join(hits)}"
        )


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


def floor_hits(layer) -> list:
    """The hit rules of a usable floor layer; refuses floor-hit for an unusable one."""
    if not isinstance(layer, dict) or layer.get("status") != "usable":
        refuse("floor-hit", "the floor layer is not usable")
    if layer.get("not_evaluated"):
        refuse("floor-hit", f"floor rules not evaluated: {layer['not_evaluated']}")
    rules = layer.get("rules")
    if not isinstance(rules, list) or not rules:
        refuse("floor-hit", "the floor layer has no rules")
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


def landing(args: dict) -> str:
    rec = record(args["--record"], LANDING_TOOL, LANDING_VERSIONS)
    hits = [h for h in floor_hits(rec["layers"]["floor"]) if h not in WAIVED_FLOOR_RULES]
    if hits:
        refuse("floor-hit", f"landing floor hits outside the waived {WAIVED_FLOOR_RULES}: {', '.join(map(str, hits))}")
    check_judgement(rec["layers"]["judgement"])
    if "--record-only" in args:
        return ""
    head = args["--head"]
    if not SHA.fullmatch(head) or rec["subject"]["head"]["commit"] != head:
        refuse("head-mismatch", f"the landing record judged {rec['subject']['head']['commit']}, not {head}")
    checks = strict_json(args["--checks"])
    if args["--checks-exit"] != "0" or not isinstance(checks, list) or not checks:
        refuse("checks-not-green", "the PR's checks are missing or could not be read")
    buckets = [c.get("bucket") if isinstance(c, dict) else None for c in checks]
    if any(b not in ("pass", "skipping") for b in buckets) or "pass" not in buckets:
        refuse("checks-not-green", f"not every check passed: {sorted(set(map(str, buckets)))}")
    changed = [line for line in Path(args["--changed"]).read_text(encoding="utf-8").splitlines() if line]
    if not changed:
        refuse("no-changes", "the change lists no changed path")
    check_protected(changed, "the change")
    return ""


def flat(text: str) -> str:
    """Text on one line, its runs of whitespace one space, as the floor writes it in its reasons."""
    return " ".join(text.split())


def frontmatter_command(path: str) -> list:
    """`tool frontmatter show PATH`: $MSW_RUST_BIN when set, else runner-at-base.sh of this checkout."""
    binary = os.environ.get("MSW_RUST_BIN", "")
    if binary:
        return [binary, "tool", "frontmatter", "show", path]
    return ["bash", str(ROOT / ".mintswarm/dogfood/runner-at-base.sh"), "frontmatter", "show", path]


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
            shown = subprocess.run(frontmatter_command(path), capture_output=True)
        except OSError:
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


def related_stops(path: str) -> list:
    """The `duplicate` and `contradicts` rows of the document's related list, each as `<relation> <item>`, read
    through `tool frontmatter show`; an absent or null list reads as empty. A frontmatter the tool refuses or a
    list that is not one of objects raises ValueError, which refuses `unreadable-input`."""
    try:
        shown = subprocess.run(frontmatter_command(path), capture_output=True)
    except OSError as exc:
        raise ValueError(f"cannot read the frontmatter of {path}") from exc
    if shown.returncode != 0:
        raise ValueError(f"the frontmatter of {path} is not usable")
    frontmatter = json.loads(shown.stdout.decode("utf-8"))
    if not isinstance(frontmatter, dict):
        raise ValueError(f"the frontmatter of {path} is not a mapping")
    rows = frontmatter.get("related") or []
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


def footprint_files(path: str) -> list:
    """`files` and `new_files` of the plan's frontmatter footprint, read through `tool frontmatter show`."""
    try:
        shown = subprocess.run(frontmatter_command(path), capture_output=True)
    except OSError as exc:
        raise ValueError(f"cannot read the frontmatter of {path}") from exc
    if shown.returncode != 0:
        raise ValueError(f"the frontmatter of {path} is not usable")
    frontmatter = json.loads(shown.stdout.decode("utf-8"))
    footprint = frontmatter.get("footprint") if isinstance(frontmatter, dict) else None
    if not isinstance(footprint, dict):
        raise ValueError("the plan has no footprint")
    return list(footprint.get("files") or []) + list(footprint.get("new_files") or [])


def plan(args: dict) -> str:
    rec = record(args["--record"], PLAN_TOOL, PLAN_VERSIONS)
    data = Path(args["--plan"]).read_bytes()
    if rec["subject"]["plan"]["sha256"] != hashlib.sha256(data).hexdigest():
        refuse("digest-mismatch", "the decision record was made for another plan")
    if rec["subject"]["base"]["commit"] != args["--base"]:
        refuse(
            "base-mismatch", f"the decision record read the base {rec['subject']['base']['commit']}, not the job base"
        )
    check_related(args["--plan"], "plan")
    for hit in floor_hits(rec["layers"]["floor"]):
        if hit in WAIVED_FLOOR_RULES:
            continue
        if hit != "blocking-questions":
            refuse("floor-hit", f"plan floor hit outside the waived rules: {hit}")
        questions = plan_questions(rec["layers"]["floor"], {"analysis": args["--analysis"], "plan": args["--plan"]})
        records = qa_records(comments(args["--qa"]), args["--keeper"], args["--bee"], args["--cutover"])
        open_ = [q for q in questions if not any(flat(q) in flat(body) for body in records)]
        if not questions or open_:
            refuse("unanswered-question", f"no Q&A record answers: {open_ or 'the blocking questions'}")
    check_judgement(rec["layers"]["judgement"])
    check_protected(footprint_files(args["--plan"]), "the plan's footprint")
    return ""


def approval(args: dict) -> str:
    if "--kind" in args:
        return approval_comment(args)
    # 3 is the watcher's "lines printed, a fact not recorded": its lines stand, and the caller
    # reports the unrecorded fact.
    if args["--watch-exit"] not in ("0", "3"):
        refuse("watcher-failed", f"watch-plan-approvals.py exited {args['--watch-exit']}")
    issue, sha = args["--issue"], args["--sha"]
    pattern = re.compile(rf"^hand-set #{re.escape(issue)} by (\S+) package (\S+) sha256 ([0-9a-f]{{64}})$")
    for line in Path(args["--watch"]).read_text(encoding="utf-8").splitlines():
        match = pattern.match(line.strip())
        if match:
            login, package, digest = match.groups()
            if digest != sha:
                refuse("digest-mismatch", f"the approval names the package digest {digest}, not {sha}")
            return f"{login}\n{package}\n"
    refuse("no-approval-line", f"watch-plan-approvals.py printed no matching approval for #{issue}")


def approval_comment(args: dict) -> str:
    if args["--kind"] not in ("plan", "design", "decomposition"):
        raise Usage()
    comment, package = strict_json(args["--comment-json"]), strict_json(args["--package-json"])
    user = comment.get("user") or {}
    login = str(user.get("login") or "")
    if not login or login.lower().endswith("[bot]") or user.get("type") == "Bot":
        refuse("approver-bot", f"the comment is by a bot, {login!r}")
    if login.lower() != args["--owner"].lower():
        refuse("approver-not-owner", f"the comment is by {login}, not the issue owner {args['--owner']}")
    if args["--permission"] not in ("write", "maintain", "admin"):
        refuse("approver-no-write", f"{login} has {args['--permission']} permission, not write or higher")
    if comment.get("updated_at") != comment.get("created_at"):
        refuse("comment-edited", "the comment was edited after it was posted")
    if not str(comment.get("created_at") or "") > str(package.get("created_at") or ""):
        refuse("comment-before-package", "the comment predates the latest package")
    first = str(comment.get("body") or "").replace("\r\n", "\n").split("\n", 1)[0].strip()
    accepted = ("approve", "/approve-plan") if args["--kind"] == "plan" else ("approve",)
    if first.lower() not in accepted:
        refuse("not-approve", f"the comment's first line is {first[:40]!r}, not approve")
    kind = args["--kind"].capitalize()
    digest = re.search(rf"^{kind} sha256: ([0-9a-f]{{64}})$", str(package.get("body") or ""), re.M)
    if not digest:
        raise ValueError("the package names no digest")
    return f"{login}\n{package['html_url']}\n{digest.group(1)}\n"


def decomposition(args: dict) -> str:
    path = args["--assessment"]
    try:
        shown = subprocess.run(frontmatter_command(path), capture_output=True)
    except OSError as exc:
        raise ValueError(f"cannot read the frontmatter of {path}") from exc
    if shown.returncode != 0:
        raise ValueError(f"the frontmatter of {path} is not usable")
    frontmatter = json.loads(shown.stdout.decode("utf-8"))
    envelope = frontmatter.get("envelope") if isinstance(frontmatter, dict) else None
    if not isinstance(envelope, dict):
        raise ValueError("the assessment has no envelope")
    check_judgement(dict(envelope, hard_triggers=envelope.get("hard_triggers") or []), need_status=False)
    check_related(args["--decomposition"], "decomposition")
    if args["--floor-exit"] != "0":
        refuse("floor-failed", f"the decomposition floor exited {args['--floor-exit']}")
    return ""


def load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def identities(args: dict) -> str:
    bee = load("msw_assign_approvers", ASSIGN_APPROVERS).bee_login()
    keeper = load("msw_watch_plan_approvals", WATCH_PLAN_APPROVALS).keeper_login()
    cutover = load("msw_ancestor_decisions", ANCESTOR_DECISIONS).BEE_CUTOVER
    return f"{bee}\n{keeper}\n{cutover}\n"


class Usage(Exception):
    pass


# Each subcommand's forms: (required flags with values, optional flags with values, switches).
FORMS = {
    "landing": [
        (("--record",), (), ("--record-only",)),
        (("--record", "--checks", "--checks-exit", "--changed", "--head"), (), ()),
    ],
    "plan": [
        (("--record", "--plan", "--analysis", "--base", "--qa", "--keeper", "--bee", "--cutover"), (), ()),
    ],
    "approval": [
        (("--issue", "--sha", "--watch", "--watch-exit"), (), ("--hand-set",)),
        (("--kind", "--comment-json", "--package-json", "--owner", "--permission"), (), ()),
    ],
    "decomposition": [(("--decomposition", "--assessment", "--floor-exit"), (), ())],
    "identities": [((), (), ())],
}
RUN = {"landing": landing, "plan": plan, "approval": approval, "decomposition": decomposition, "identities": identities}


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
