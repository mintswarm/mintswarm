#!/usr/bin/env python3
"""The data and checks of the approval packages and the TL;DR comment; the msw-plan-package skill owns it.

    package.py band ASSESSMENT           `<Band name> · <confidence>|<band>|<reason>`, or `unusable|unusable|`
    package.py tldr PLAN URL             the data of the TL;DR comment for the plan artefact at URL, as JSON
    package.py plan JOB BASE VALUES      the plan package's data, as JSON
    package.py design JOB BASE VALUES DATA_FILE   the design package's data, as JSON
    package.py decomposition JOB VALUES  the decomposition package's data, as JSON
    package.py review JOB KIND           exit 2 unless the job's review file reads, for the KIND artefact
    package.py pr JOB VALUES DATA_FILE   the PR package's data, as JSON
    package.py check PACKAGE MODE_LINE   exit 1 unless the plane can read the finished package

Every `mintswarm-runner tool` this script runs goes through one helper, `runner`: `$MSW_RUST_BIN tool ...`
when MSW_RUST_BIN is set, else runner-at-base.sh of this checkout with `--head origin/<work branch>`, so the
binary is built at the work branch's tip, whatever a job's fork point; the work branch is MSW_WORK_BRANCH, or
what `project-setup.py work-branch` beside runner-at-base.sh prints when it is unset, and one it cannot read
is exit 2.

`band` reads the `envelope` of the assessment's frontmatter through `tool frontmatter show`, an absent or null
`hard_triggers` or `doubts` read as empty; when the tool cannot run, refuses the frontmatter or shows
no envelope, it prints `unusable|unusable|`. `tldr` prints `bullets`, null when the plan has no usable
TL;DR, and `plan`, the URL. It takes the section right after the plan's summary line when it is
`## TL;DR` with three to six one-line `- ` bullets, none holding a URL, a backtick that is unpaired,
doubled or after a backslash, or, outside code spans, `@`, `<`, `>`, `$`, `](`, `][`, `]:`, a bare `#N`,
`owner/repo#N`, `GH-N`, a 40-hex SHA, an escaped punctuation character or an HTML entity.

These commands gather facts and hold no wording: the templates under
.mintswarm/pipelines/templates/packages/ do. Every key is always there, an absent fact as null or [],
since a strict render faults on a missing one. VALUES is a JSON file of what the script knows:

- for `plan`: `urls` (plan, tldr, assessment, decision and shadow), `mode_line`, `commands`, `size` (the
  lines of `tool size plan`, or null when it failed) and `remark` (`text` and its `file`). A null
  `mode_line` means the approval mode `human`, where no floor, assessment or decision ran: `assessment`
  and `floor_hits` are then null, and neither of their records is read;
- for `design`: `urls` (design and analysis) and `commands`;
- for `decomposition`: `urls` (decomposition and assessment), `commands`, `judged` (whether the session
  approves it under the judged-80 policy) and `remark`;
- for `pr`: `plan_mode` and `landing_mode`.

`plan`, `design` and `decomposition` each read outputs/review-line.json of JOB, the review file the
session writes when the artefact review rounds end, as `review` checks it. It holds exactly `sha256`,
the sha256 of inputs/artefacts/KIND.md when the rounds ended; `rounds`, at least 1; `verdict`, `pass`
or `changes_required`; `findings`, a count per severity (`blocker`, `major`, `minor`, `nit`); `answers`,
the `fixed`, `disputed` and `left` counts; and `accepted`, a list of `round`, between 1 and `rounds`,
`url`, a https://github.com/ URL, and `findings`, a non-empty list of `id` and `severity`. Every count
is an integer of 0 or more. A missing file, a key missing or unknown, a bad value or a sha256 of another
revision is exit 2, naming review-line.json and the key, in `review` and the three data builders alike.

`plan` reads the plan's frontmatter as `band` reads an assessment's, outputs/decision.json and
outputs/floor-run1.json of JOB, the packages of outputs/screen.json through `tool screen packages`, and the
plan's glossary changes against the glossary at commit BASE through `tool glossary changes`, the listing the
auto-approval comment renders. `design` reads the design's frontmatter, its glossary changes through
`tool glossary changes` as `plan` does, and the session's DATA_FILE: `decisions` and `summary`, lists of
texts; and, both optional, `revision`, such a list, and `decision`, a text; no list of it may be empty.
`decomposition` reads the decomposition's frontmatter, the envelope of outputs/assessment.md and
outputs/floor.json, whose result is null when the file is missing or was made for another decomposition.
`pr` reads outputs/landing.json of JOB when it is there, and the session's DATA_FILE: `change`, a list of
texts, and `links`, with `review` and the optional `others`, a list of `label` and `url`; and, both
optional, `decision`, a text, and `external_steps`, a list of texts.

Text a model wrote goes through `plain`, which breaks every form GitHub links; the engine escapes HTML.
Footprint paths, which the template shows in a code fence, keep their text (`literal`). The TL;DR
bullets and the session's own Markdown, the remark and the texts of DATA_FILE, are printed raw, so
`safe_bullet` makes a TL;DR with a doubtful bullet unusable, and `raw_problem` refuses session text
that could end a fold early, hide the text after it or hold words Markdown does not show, naming the
line. A refusal, like any unusable input, is exit 2 with the file named.

`check` wants one Mode line, MODE_LINE itself, or none when MODE_LINE is empty, and one binding list
opener, on the third line, as the plane's readers in crates/rules find them; it exits 1 with the problem
otherwise.
"""

import hashlib
import json
import os
import re
import subprocess
import sys
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
PROJECT_SETUP = ROOT / ".mintswarm/dogfood/project-setup.py"
RUNNER_AT_BASE = ROOT / ".mintswarm/dogfood/runner-at-base.sh"

NAMES = {
    "blocked": "Blocked",
    "uncertain": "Uncertain",
    "needs-review": "Needs review",
    "likely-safe": "Likely safe",
    "safe": "Safe",
}

ZERO_WIDTH_SPACE = "\u200b"
# The forms GitHub links even when the text is escaped, each matched up to where the space goes.
LINKED = re.compile(
    r"@"  # a mention or a mail address
    r"|\](?=[(\[:])"  # a Markdown link, a reference link or a link definition
    r"|:(?=//)"  # a bare URL
    r"|\\(?=[!-/:-@\[-`{-~]|$)"  # an escape, which Markdown drops, joining the form around it
    r"|www(?=\.)"
    r"|#(?=\d)|GH-(?=\d)"  # an issue reference
    r"|(?<![0-9a-z])[0-9a-f](?=[0-9a-f]{6,39}(?![0-9a-z]))",  # a commit
    re.I | re.A,
)
ISSUE = re.compile(r"(?:[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)?#[0-9]+")

MODE_OPEN = "- **Mode `"
BINDINGS_OPEN = "<!-- mintswarm: bindings"


class DataError(Exception):
    """Input that gives no package: exit 2."""


def work_branch() -> str:
    """MSW_WORK_BRANCH, or the work branch `project-setup.py work-branch` prints when it is unset."""
    branch = os.environ.get("MSW_WORK_BRANCH", "")
    if branch:
        return branch
    try:
        shown = subprocess.run([sys.executable, "-I", str(PROJECT_SETUP), "work-branch"], capture_output=True, cwd=ROOT)
    except OSError as exc:
        raise DataError(f"cannot read the work branch: {exc}") from exc
    branch = shown.stdout.decode("utf-8", "replace").strip()
    if shown.returncode != 0 or not branch or "\n" in branch:
        raise DataError("project-setup.py work-branch gives no work branch")
    return branch


def runner(*args: str) -> list:
    """The command line of `mintswarm-runner tool ARGS`: $MSW_RUST_BIN when set, else runner-at-base.sh of
    this checkout, built at the work branch's tip."""
    binary = os.environ.get("MSW_RUST_BIN", "")
    if binary:
        return [binary, "tool", *args]
    return ["bash", str(RUNNER_AT_BASE), "--head", f"origin/{work_branch()}", *args]


def shown_frontmatter(path: str):
    """The document's frontmatter as `tool frontmatter show` prints it, or None."""
    try:
        shown = subprocess.run(runner("frontmatter", "show", path), capture_output=True)
    except (OSError, DataError):
        return None
    if shown.returncode != 0:
        return None
    try:
        frontmatter = json.loads(shown.stdout.decode("utf-8"))
    except ValueError:
        return None
    return frontmatter if isinstance(frontmatter, dict) else None


def shown_envelope(path: str):
    """The `envelope` of the document's frontmatter, its absent lists filled in, or None."""
    envelope = (shown_frontmatter(path) or {}).get("envelope")
    if not isinstance(envelope, dict):
        return None
    return dict(envelope, hard_triggers=envelope.get("hard_triggers") or [], doubts=envelope.get("doubts") or [])


def band(path: str) -> str:
    envelope = shown_envelope(path)
    if envelope is None:
        return "unusable|unusable|"
    name = NAMES.get(envelope.get("band"), envelope.get("band"))
    reason = str(envelope.get("reason", "")).replace("|", "/")[:300]
    return f"{name} · {envelope.get('confidence')}|{envelope.get('band')}|{reason}"


def tldr_bullets(path: str):
    """The bullet lines of the plan's TL;DR, or None when it has no usable one."""
    lines = Path(path).read_text().split("\n")
    heading = next((k for k, line in enumerate(lines) if line.startswith("## ")), None)
    if heading is None or lines[heading].rstrip() != "## TL;DR":
        return None
    end = next((k for k in range(heading + 1, len(lines)) if lines[k].startswith("## ")), len(lines))
    bullets = [line for line in lines[heading + 1 : end] if line.strip()]
    if not 3 <= len(bullets) <= 6 or not all(line.startswith("- ") for line in bullets):
        return None
    return bullets if all(safe_bullet(line) for line in bullets) else None


def safe_bullet(line: str) -> bool:
    """Whether a bullet may be printed raw. Each is a block of its own, so when every backtick stands
    alone, none after a backslash, and no `<` is outside the spans, they pair from left to right
    in Markdown as they do here, and what a span holds is code beyond doubt."""
    if line.count("`") % 2 or re.search(r"``|\\`|://|www\.", line, re.I):
        return False
    bare = re.sub(r"`[^`]*`", " ", line)
    if re.search(r"[@<>$]|\][(\[:]|#\d|GH-\d|\b[0-9a-f]{40}\b", bare, re.I):
        return False
    return not re.search(r"\\[!-/:-@\[-`{-~]|&#?\w+;", bare)


def tldr_data(path: str, url: str) -> dict:
    bullets = tldr_bullets(path)
    return {"bullets": None if bullets is None else [line[2:].strip() for line in bullets], "plan": url}


# --- text ----------------------------------------------------------------


def literal(text) -> str:
    """Text without line breaks, control or format characters, for a code fence, where nothing links."""
    return "".join(c for c in str(text) if unicodedata.category(c) not in ("Cc", "Cf", "Zl", "Zp"))


def plain(text) -> str:
    """Text a model wrote on one line, without control or format characters, every form GitHub links
    and every Markdown escape broken by a zero-width space. Emphasis, strike-through, emoji codes and
    `$` maths stay live: they change how the text looks, and neither notify, link nor hide."""
    flat = literal(" ".join(str(text).split()))
    return LINKED.sub(lambda m: m.group(0) + ZERO_WIDTH_SPACE, " ".join(flat.split()))


def plains(items) -> list:
    return [plain(item) for item in items or []]


def related_item(item: str) -> str:
    """A related row's item, unchanged and so linked when it is exactly `#N` or `owner/repo#N`."""
    return item if ISSUE.fullmatch(item) else plain(item)


FENCE_LIKE = re.compile(r"(?:[ \t>]|[-*+][ \t]|[0-9]{1,9}[.)][ \t])*(?:`{3}|~{3})")
# A code span that is one beyond doubt, wherever the text stands, after any opening round
# brackets, straight quotes or asterisks. A line start or a space comes first, so that no bare URL takes in its backtick.
CODE_SPAN = re.compile(r"(?m)(?:^|(?<=[ \t]))([(\"'*]*)`[^`|\n]+`")

# A tag, a comment, a declaration or an instruction, but not a link in angle brackets such as <https://a.b>.
HTML = re.compile(r"<(?![a-z][a-z0-9+.-]{1,31}:[^\s<>]*>)[a-z/!?][a-z0-9]*", re.I)


def scan_fences(lines: list) -> tuple:
    """The first code fence that is not closed, not at the start of its line or with words after its
    first on its opening line, or None, and the lines with every fenced one, its opening and closing
    lines included, made blank, so that an index into them is a line number less one."""
    fence, masked = None, []
    for number, line in enumerate(lines, 1):
        if fence is not None:
            masked.append("")
            closes = re.fullmatch(r" {0,3}(`{3,}|~{3,})[ \t]*", line)
            if closes and closes.group(1)[0] == fence[0] and len(closes.group(1)) >= len(fence):
                fence = None
            continue
        opens = re.match(r"`{3,}(?=[^`]*$)|~{3,}", line)
        if opens:
            if len(line[opens.end() :].split()) > 1:
                words = "a code fence with words after its first on its opening line, which GitHub does not show"
                return f"{words}, on line {number}", masked
            fence = opens.group(0)
            masked.append("")
        elif FENCE_LIKE.match(line):
            return "a code fence that is not at the start of its line", masked
        else:
            masked.append(line)
    return None if fence is None else "a code fence that is not closed", masked


# What may open a line before a definition or a table's header: spaces, quote and list markers and a
# task checkbox.
PREFIX = re.compile(r"^(?:[ \t>]|[-*+][ \t]|[0-9]{1,9}[.)][ \t]|\[[ \txX]\][ \t])*")
# A link or footnote definition, whose label may span lines but not a blank one.
DEFINITION = re.compile(PREFIX.pattern + r"\[(?:\\.|[^\[\]\\\n]|\n(?![ \t>]*\n))*\]:", re.M)
# A link or an image without text.
EMPTY_LINK = re.compile(r"\[[ \t]*\]\(")
# A table's delimiter row.
DELIMITER = re.compile(r"\|?[ \t]*:?-+:?[ \t]*(?:\|[ \t]*:?-+:?[ \t]*)*\|?[ \t]*")


def raw_problem(text: str):
    """What in the session's own Markdown could end a fold early, hide the text after it or hold words
    Markdown does not show, or None.

    It refuses a fence that is not closed or not at the start of its line, a `details` tag, a comment
    that does not close on the line it opens on and, outside fences, any HTML at all, closed comments
    included, since an element, a quoted attribute or a declaration left open takes in what follows,
    and a `<!--` may open no comment. A link in angle brackets is no HTML. A one-backtick code span on
    one line may name any of these, but only in a text whose every backtick belongs to such a span
    and which holds no other `<`, since a stray backtick can pair with a span's and leave what it
    holds live. A link's address and title, a reference's label and `$` maths are read before code
    spans and can take in one backtick, so beside one no span may hold the character that ends it.

    Outside fences it also refuses what Markdown keeps from the page: a link or footnote definition,
    after any quote or list markers or task checkbox, so a reference link is written inline; a link
    or image without text; and a table row with more cells than its header. A fence's opening line
    with more than one word after its run is refused too. Each of these refusals names the line,
    counted from 1 in TEXT."""
    lines = text.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    problem, masked = scan_fences(lines)
    return problem or fold_problem(lines, masked) or hidden_problem(masked)


def fold_problem(lines: list, masked: list):
    """The HTML, `details` tag or open comment in LINES that could end a fold early, or None."""
    text = "\n".join(lines)
    rest = CODE_SPAN.sub(r"\1", text)
    spans = "".join(span.group(0) for span in CODE_SPAN.finditer(text))
    early = (("](" in text, ")"), ("][" in rest, "]"), ("$" in rest, "$"))
    taken = any(opened and end in spans for opened, end in early)
    if not taken and "`" not in rest and "<" not in rest:
        return None
    for line in lines:
        if re.search(r"</?details", line, re.I):
            return "a <details> tag"
        for opener in re.finditer("<!--", line):
            if "-->" not in line[opener.end() :]:
                return "a comment <!-- that does not close on its own line"
    for line in masked:
        found = HTML.search(line)
        if found:
            hint = "; check the backticks: each must belong to a `span` after a space" if "`" in rest else ""
            hint = "; beside a link or `$`, no code span may hold `)`, `]` or `$`" if taken else hint
            return f"HTML, at {found.group(0)}{hint}"
    return None


def cell_count(row: str) -> int:
    """The cells of a table row, split at every pipe not after a backslash, as GFM does."""
    row = row.strip()
    row = row[1:] if row.startswith("|") else row
    row = row[:-1] if row.endswith("|") and not row.endswith("\\|") else row
    return len(re.split(r"(?<!\\)\|", row))


# What surely opens paragraph text: a letter, a backtick, a bracket that opens no footnote, or a digit
# that starts no list item.
TEXT_START = r"(?:[^\W\d_]|`|\[(?!\^)|[0-9](?![0-9]*[.)](?:[ \t]|$)))"
# A line inside a code span that surely goes on with its paragraph: after any spaces, it opens as text.
CONTINUES = re.compile(r"[ \t]*" + TEXT_START)
# A line that surely holds paragraph text: fewer than 4 spaces, any quote or list markers, each list
# marker followed by one space, and a task checkbox, then text, so that it is no heading or code.
PARAGRAPH = re.compile(r" {0,3}(?:> ?|[-*+] |[0-9]{1,9}[.)] )*(?:\[[ xX]\] )?" + TEXT_START)


def blank_spans(text: str) -> str:
    """TEXT with each code span made spaces, its line breaks kept, so that what it holds is read as no
    Markdown and the line numbers stay. A span runs over lines only when its opening line and every
    line in it are surely paragraph text; any doubt leaves its backticks unpaired, so that what
    stands between them is checked."""
    runs = [run for run in re.finditer(r"`+", text) if not text[: run.start()].endswith("\\")]
    out, k = list(text), 0
    while k < len(runs):
        opening = runs[k]
        first = text[text.rfind("\n", 0, opening.start()) + 1 :].split("\n", 1)[0]
        for j in range(k + 1, len(runs)):
            inside = text[opening.end() : runs[j].start()]
            later = inside.split("\n")[1:]
            if later and not (PARAGRAPH.match(first) and all(CONTINUES.match(line) for line in later)):
                break
            if len(runs[j].group(0)) == len(opening.group(0)):
                for i in range(opening.start(), runs[j].end()):
                    out[i] = "\n" if text[i] == "\n" else " "
                k = j
                break
        k += 1
    return "".join(out)


def hidden_problem(masked: list):
    """The first line outside fences and code spans that holds words Markdown does not show, or None."""
    text = blank_spans("\n".join(masked))
    found = DEFINITION.search(text)
    if found:
        number = text.count("\n", 0, found.start()) + 1
        line = masked[number - 1][:60]
        return (
            f"a link or footnote definition, which Markdown does not show, on line {number}: {line}; "
            "write a link inline, as [text](address)"
        )
    found = EMPTY_LINK.search(text)
    if found:
        number = text.count("\n", 0, found.start()) + 1
        return f"a link without text, which Markdown does not show, on line {number}"
    rows = [re.sub(r"^[ \t>]*", "", line) for line in masked]
    for k in range(1, len(masked)):
        header = masked[k - 1][PREFIX.match(masked[k - 1]).end() :]
        if not header.strip() or not DELIMITER.fullmatch(rows[k]) or "|" not in header + rows[k]:
            continue
        width = cell_count(header)
        if cell_count(rows[k]) != width:
            continue
        for number in range(k + 2, len(masked) + 1):
            if not rows[number - 1].strip():
                break
            if cell_count(rows[number - 1]) > width:
                words = "a table row with more cells than its header, which GitHub does not show"
                return f"{words}, on line {number}"
    return None


# --- the data the packages share --------------------------------------------


def load_json(path: Path):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise DataError(f"cannot read {path}: {exc}") from exc


def decision_bullet(bullets: list) -> tuple:
    """The text of the TL;DR's `Maintainer:` bullet, or None, and the text of the other bullets."""
    asked, others = None, []
    for line in bullets:
        found = re.match(r"- +(?:\*\*Maintainer:\*\*|\*\*Maintainer\*\*:|Maintainer:)\s*(.*)", line)
        if found and asked is None:
            asked = found.group(1).strip()
        else:
            others.append(line[2:].strip())
    return asked or None, others


def question_data(question: dict) -> dict:
    """One question, `taken` being the labels of its selected options or its open answer, or
    null."""
    options = question.get("options") or []
    recommendation = question.get("recommendation") or {}
    selected = [option["label"] for option in options if option.get("selected")]
    taken = recommendation.get("answer") or "; ".join(selected)
    references = [
        f"{r['target']}, lines {r['lines']}" if r.get("lines") else r["target"]
        for r in question.get("references") or []
    ]
    return {
        "id": plain(question["id"]),
        "question": plain(question["question"]),
        "why": plain(question["why"]),
        "taken": plain(taken) or None,
        "reason": plain(recommendation.get("reason") or "") or None,
        "options": [
            {
                "label": plain(option["label"]),
                "consequence": plain(option["consequence"]),
                "trade_off": plain(option.get("trade_off") or "") or None,
                "taken": bool(option.get("selected")),
            }
            for option in options
        ],
        "references": plains(references),
    }


def questions_data(questions) -> tuple:
    """The open questions and the assumptions, each as `question_data` gives it."""
    open_, taken = [], []
    for question in questions or []:
        (taken if question["kind"] == "assumption" else open_).append(question_data(question))
    return open_, taken


def related_data(rows) -> list:
    return [
        {"item": related_item(row["item"]), "relation": plain(row["relation"]), "evidence": plain(row["evidence"])}
        for row in rows or []
    ]


def remark_text(remark: dict):
    """The session's remark, or None for an empty one; one that could break a fold is refused."""
    problem = raw_problem(remark["text"])
    if problem:
        raise DataError(f"the remark {remark['file']} holds {problem}")
    text = remark["text"].strip("\r\n")
    return text if text.strip() else None


def artefact_frontmatter(path: Path) -> dict:
    frontmatter = shown_frontmatter(str(path))
    if frontmatter is None:
        raise DataError(f"the frontmatter of {path} does not read")
    return frontmatter


def judgement_data(layer: dict) -> dict:
    """The judgement layer of a decision or landing record; one without a confidence is unusable."""
    status = layer.get("status")
    if status == "usable" and (type(layer.get("confidence")) is not int or layer.get("band") not in NAMES):
        status = "unusable"
    usable = status == "usable"
    doubts = layer.get("doubts") or [] if usable else []
    return {
        "status": status if status in ("usable", "not-run") else "unusable",
        "band": NAMES[layer["band"]] if usable else None,
        "confidence": layer["confidence"] if usable else None,
        "reason": (plain(" ".join(layer.get("reasons") or [])) or None) if usable else None,
        "hard_triggers": plains(layer.get("hard_triggers")) if usable else [],
        "doubts": [{key: plain(doubt[key]) for key in ("statement", "consequence", "resolution")} for doubt in doubts],
    }


def floor_hits(rules) -> list:
    return [
        {"rule": plain(rule["rule"]), "reasons": plains(rule.get("reasons"))}
        for rule in rules or []
        if rule["result"] == "hit"
    ]


# --- the plan package --------------------------------------------------------


def footprint_data(footprint: dict) -> dict:
    files, new = footprint.get("files") or [], footprint.get("new_files") or []
    paths = files + [path for path in new if path not in files]
    return {
        "files": [{"path": literal(path), "new": path in new} for path in paths],
        "new_files": len(new),
        "estimated_lines": footprint.get("estimated_lines"),
        "production_lines": footprint.get("production_lines"),
        "external_steps": plains(footprint.get("external_steps")),
        "gate_changes": plains(footprint.get("gate_changes")),
        "overridden_assumptions": [
            {"assumption": plain(item["assumption"]), "reason": plain(item["reason"])}
            for item in footprint.get("overridden_assumptions") or []
        ],
    }


def size_data(size: dict, lines) -> dict:
    """The size the factory uses, from the lines of `tool size plan`; its value is null without them."""
    value = re.search(r"^size: (\S+)$", lines or "", re.M)
    raised = re.search(r"^size raised from (\S+) to ", lines or "", re.M)
    return {
        "value": value.group(1) if value else None,
        "raised_from": raised.group(1) if raised else None,
        "reasons": plains(size.get("reasons")),
    }


def glossary_data(artefact: Path, base: str) -> dict:
    """The artefact's glossary changes against the glossary at commit base, as `tool glossary changes`
    lists them, its texts made plain: `status` is `none`, `changes`, `unusable-plan` or `unusable-glossary`."""
    shown = subprocess.run(
        runner(
            "glossary", "--worktree", str(ROOT), "changes", "--changes-from", str(artefact.resolve()), "--base", base
        ),
        capture_output=True,
    )
    if shown.returncode != 0:
        raise DataError(f"tool glossary changes refused {artefact}: {shown.stderr.decode('utf-8', 'replace').strip()}")
    try:
        listed = json.loads(shown.stdout.decode("utf-8"))
        data = {"status": listed["status"], "adds": [], "changes": [], "removes": []}
        for entry in listed["adds"]:
            data["adds"].append({key: plain(entry[key]) for key in ("term", "kind", "definition")})
        for entry in listed["changes"]:
            row = {key: plain(entry[key]) for key in ("term", "kind", "definition", "old_definition")}
            row["old_kind"] = None if entry["old_kind"] is None else plain(entry["old_kind"])
            for key in ("gains", "loses"):
                row[key] = [{"list": found["list"], "items": plains(found["items"])} for found in entry[key]]
            data["changes"].append(row)
        for entry in listed["removes"]:
            definition = entry["definition"]
            data["removes"].append(
                {"term": plain(entry["term"]), "definition": None if definition is None else plain(definition)}
            )
    except (ValueError, KeyError, TypeError) as exc:
        raise DataError(f"tool glossary changes printed no listing for {artefact}") from exc
    return data


def fact(record, *keys):
    """The value under keys in a package of the screen record as plain text, or null when absent."""
    for key in keys:
        record = record.get(key) if isinstance(record, dict) else None
    if isinstance(record, bool):
        return "yes" if record else "no"
    return None if record is None else plain(record)


def screened(path: Path):
    """The packages of the screen record at path as `tool screen packages` prints them, or None for a record it
    answers `unusable-record`; a run that fails or prints neither raises DataError, since it says nothing of the
    record."""
    shown = subprocess.run(runner("screen", "packages", "--record", str(path.resolve())), capture_output=True)
    if shown.returncode != 0:
        raise DataError(f"tool screen packages refused {path}: {shown.stderr.decode('utf-8', 'replace').strip()}")
    try:
        listed = json.loads(shown.stdout.decode("utf-8"))
        if listed["status"] == "unusable-record":
            return None
        if listed["status"] == "usable" and isinstance(listed["packages"], list):
            return listed["packages"]
    except (ValueError, TypeError, KeyError):
        pass
    raise DataError(f"tool screen packages printed no listing for {path}")


def screen_data(declared, path: Path) -> list:
    """One row per package the plan declares, its `status` `screened`, `unscreened`, `not-listed`,
    `no-record` or `unusable-record`."""
    if not declared:
        return []
    listed, missing = [], "not-listed"
    if not path.is_file():
        missing = "no-record"
    else:
        listed = screened(path)
        if listed is None:
            listed, missing = [], "unusable-record"
    rows = []
    for dependency in declared:
        key = (dependency["name"], dependency["manifest"])
        found = next((p for p in listed if (p["name"], p["manifest"]) == key), None)
        if found is not None:
            listed.remove(found)
        package = found or {"status": missing, "reason": "", "disqualifiers": []}
        problems = package.get("problems")
        advisories = problems.get("advisories") if isinstance(problems, dict) else None
        rows.append(
            {
                "name": plain(dependency["name"]),
                "manifest": plain(dependency["manifest"]),
                "status": package["status"],
                "reason": plain(package["reason"]) or None,
                "disqualifiers": plains(package["disqualifiers"]),
                "advisories": [fact(a, "id") for a in advisories or [] if fact(a, "id")],
                "typosquat_of": fact(problems, "typosquat_of"),
                "version": fact(package, "version"),
                "direct": fact(package, "dependencies", "direct"),
                "transitive": fact(package, "dependencies", "transitive"),
                "publisher": fact(package, "author", "publisher"),
                "publisher_changed": fact(package, "author", "publisher_changed"),
                "age_days": fact(package, "establishment", "age_days"),
                "releases": fact(package, "establishment", "releases"),
            }
        )
    return rows


def plan_data(job: Path, base: str, values: dict) -> dict:
    remark = remark_text(values["remark"])
    plan = job / "inputs/artefacts/plan.md"
    frontmatter = artefact_frontmatter(plan)
    bullets = tldr_bullets(str(plan))
    asked, others = (None, None) if bullets is None else decision_bullet(bullets)
    footprint = frontmatter.get("footprint") or {}
    questions, assumptions = questions_data(frontmatter.get("questions"))
    assessment = hits = None
    if values["mode_line"] is not None:
        assessment = judgement_data(load_json(job / "outputs/decision.json")["layers"]["judgement"])
        hits = floor_hits(load_json(job / "outputs/floor-run1.json")["rules"])
    return {
        "decision": asked,
        "tldr": others,
        "questions": questions,
        "assumptions": assumptions,
        "assessment": assessment,
        "urls": values["urls"],
        "footprint": footprint_data(footprint),
        "size": size_data(frontmatter.get("size") or {}, values["size"]),
        "glossary": glossary_data(plan, base),
        "floor_hits": hits,
        "packages": screen_data(footprint.get("new_dependencies"), job / "outputs/screen.json"),
        "related": related_data(frontmatter.get("related")),
        "remark": remark,
        "mode_line": values["mode_line"],
        "commands": values["commands"],
        "review": review_data(job, "plan"),
    }


# --- the session's data files ------------------------------------------------


def session_text(value, key: str) -> str:
    """One line of the session's own Markdown."""
    if not isinstance(value, str) or not value.strip():
        raise DataError(f"{key} is not a text")
    if "\n" in value or "\r" in value:
        raise DataError(f"{key} holds a line break")
    problem = raw_problem(value)
    if problem:
        raise DataError(f"{key} holds {problem}")
    return value.strip()


def session_texts(value, key: str) -> list:
    if not isinstance(value, list):
        raise DataError(f"{key} is not a list")
    return [session_text(item, f"{key}[{k}]") for k, item in enumerate(value)]


def session_list(value, key: str) -> list:
    texts = session_texts(value, key)
    if not texts:
        raise DataError(f"{key} is empty")
    return texts


def session_object(value, what: str, required: tuple, optional: tuple = ()) -> dict:
    if not isinstance(value, dict):
        raise DataError(f"{what} is not an object")
    for key in value:
        if key not in required + optional:
            raise DataError(f"{what} has the unknown key {key}")
    for key in required:
        if key not in value:
            raise DataError(f"{what} has no {key}")
    return value


def session_url(value, key: str) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"https://[^\s()<>]+", value):
        raise DataError(f"{key} is not an https:// URL")
    return value


# --- the review line -----------------------------------------------------------

REVIEW_KINDS = ("plan", "design", "decomposition")
SEVERITIES = ("blocker", "major", "minor", "nit")
ANSWERS = ("fixed", "disputed", "left")


def review_count(value, key: str, least: int = 0) -> int:
    """A count of at least `least`; a boolean is none."""
    if type(value) is not int or value < least:
        raise DataError(f"{key} is not an integer of {least} or more")
    return value


def review_counts(value, key: str, names: tuple) -> dict:
    counts = session_object(value, key, names)
    return {name: review_count(counts[name], f"{key}.{name}") for name in names}


def review_accepted(value, rounds: int) -> list:
    if not isinstance(value, list):
        raise DataError("accepted is not a list")
    groups = []
    for k, group in enumerate(value):
        key = f"accepted[{k}]"
        group = session_object(group, key, ("round", "url", "findings"))
        round_ = review_count(group["round"], f"{key}.round", 1)
        if round_ > rounds:
            raise DataError(f"{key}.round is past rounds ({rounds})")
        url = group["url"]
        if not isinstance(url, str) or not re.fullmatch(r"https://github\.com/[^\s()<>\[\]]+", url):
            raise DataError(f"{key}.url is not a https://github.com/ URL")
        if not isinstance(group["findings"], list) or not group["findings"]:
            raise DataError(f"{key}.findings is not a list of findings")
        findings = []
        for j, finding in enumerate(group["findings"]):
            finding = session_object(finding, f"{key}.findings[{j}]", ("id", "severity"))
            if not isinstance(finding["id"], str) or not plain(finding["id"]):
                raise DataError(f"{key}.findings[{j}].id is not a text")
            if finding["severity"] not in SEVERITIES:
                raise DataError(f"{key}.findings[{j}].severity is not one of {', '.join(SEVERITIES)}")
            findings.append({"id": plain(finding["id"]), "severity": finding["severity"]})
        groups.append({"round": round_, "url": url, "findings": findings})
    return groups


def review_data(job: Path, kind: str) -> dict:
    """The review line's data from outputs/review-line.json of JOB, bound to inputs/artefacts/KIND.md;
    DataError names the file and the key."""
    path = job / "outputs/review-line.json"
    try:
        if not path.is_file():
            raise DataError("the file is missing: the session writes it when the review rounds end")
        data = session_object(
            load_json(path), "the file", ("sha256", "rounds", "verdict", "findings", "answers", "accepted")
        )
        artefact = job / f"inputs/artefacts/{kind}.md"
        if not isinstance(data["sha256"], str) or not re.fullmatch(r"[0-9a-f]{64}", data["sha256"]):
            raise DataError("sha256 is not a sha256")
        try:
            laid_out = hashlib.sha256(artefact.read_bytes()).hexdigest()
        except OSError as exc:
            raise DataError(f"sha256 binds no artefact, as inputs/artefacts/{kind}.md does not read: {exc}") from exc
        if data["sha256"] != laid_out:
            raise DataError(f"sha256 is of another revision than inputs/artefacts/{kind}.md")
        rounds = review_count(data["rounds"], "rounds", 1)
        if data["verdict"] not in ("pass", "changes_required"):
            raise DataError("verdict is neither pass nor changes_required")
        return {
            "rounds": rounds,
            "verdict": data["verdict"],
            "findings": review_counts(data["findings"], "findings", SEVERITIES),
            "answers": review_counts(data["answers"], "answers", ANSWERS),
            "accepted": review_accepted(data["accepted"], rounds),
        }
    except DataError as exc:
        raise DataError(f"the review file {path}: {exc}") from exc


# --- the design package -------------------------------------------------------


def design_session(path: Path) -> dict:
    """The session's data file of a design package, checked; DataError names the file and the key."""
    try:
        data = session_object(load_json(path), "the file", ("decisions", "summary"), ("decision", "revision"))
        return {
            "decision": session_text(data["decision"], "decision") if "decision" in data else None,
            "decisions": session_list(data["decisions"], "decisions"),
            "summary": session_list(data["summary"], "summary"),
            "revision": session_list(data["revision"], "revision") if "revision" in data else [],
        }
    except DataError as exc:
        raise DataError(f"the design data file {path}: {exc}") from exc


def design_data(job: Path, base: str, values: dict, data_file: Path) -> dict:
    """Every question of a design is left to the maintainer, whatever its kind."""
    data = design_session(data_file)
    frontmatter = artefact_frontmatter(job / "inputs/artefacts/design.md")
    return dict(
        data,
        questions=[question_data(q) for q in frontmatter.get("questions") or []],
        urls=values["urls"],
        glossary=glossary_data(job / "inputs/artefacts/design.md", base),
        related=related_data(frontmatter.get("related")),
        commands=values["commands"],
        review=review_data(job, "design"),
    )


# --- the decomposition package --------------------------------------------------


def child_data(child: dict) -> dict:
    return {
        "key": plain(child["key"]),
        "kind": plain(child["kind"]),
        "title": plain(child["title"]),
        "components": plains(child.get("components")),
        "existing": f"#{int(child['existing'])}" if child.get("existing") else None,
        "after": plains(child.get("depends_on")),
        "waits_for": [f"#{int(number)}" for number in child.get("external_waits") or []],
    }


def floor_data(path: Path, decomposition: Path):
    """The floor's verdict and hits, or None when the record is missing or of another decomposition."""
    if not path.is_file():
        return None
    record = load_json(path)
    try:
        if record["decomposition"]["sha256"] != hashlib.sha256(decomposition.read_bytes()).hexdigest():
            return None
        return {"verdict": plain(record["verdict"]), "hits": floor_hits(record["rules"])}
    except (KeyError, TypeError) as exc:
        raise DataError(f"{path} is no decomposition floor record: {exc!r}") from exc


def envelope_data(path: Path) -> dict:
    envelope = shown_envelope(str(path))
    if envelope is None:
        return judgement_data({"status": "unusable"})
    return judgement_data(dict(envelope, status="usable", reasons=[envelope.get("reason") or ""]))


def decomposition_data(job: Path, values: dict) -> dict:
    remark = remark_text(values["remark"])
    path = job / "inputs/artefacts/decomposition.md"
    frontmatter = artefact_frontmatter(path)
    questions, assumptions = questions_data(frontmatter.get("questions"))
    return {
        "judged": values["judged"],
        "questions": questions,
        "assessment": envelope_data(job / "outputs/assessment.md"),
        "children": [child_data(child) for child in frontmatter.get("children") or []],
        "assumptions": assumptions,
        "urls": values["urls"],
        "floor": floor_data(job / "outputs/floor.json", path),
        "related": related_data(frontmatter.get("related")),
        "remark": remark,
        "commands": values["commands"],
        "review": review_data(job, "decomposition"),
    }


# --- the PR package --------------------------------------------------------


def session_data(path: Path) -> dict:
    """The session's data file, checked; DataError names the file and the key."""
    try:
        data = session_object(load_json(path), "the file", ("change", "links"), ("decision", "external_steps"))
        links = session_object(data["links"], "links", ("review",), ("others",))
        others = links.get("others", [])
        if not isinstance(others, list):
            raise DataError("links.others is not a list")
        others = [session_object(o, f"links.others[{k}]", ("label", "url")) for k, o in enumerate(others)]
        change = session_list(data["change"], "change")
        return {
            "decision": session_text(data["decision"], "decision") if "decision" in data else None,
            "change": change,
            "external_steps": session_texts(data.get("external_steps", []), "external_steps"),
            "review": session_url(links["review"], "links.review"),
            "links": [
                {
                    "label": plain(session_text(o["label"], f"links.others[{k}].label")),
                    "url": session_url(o["url"], f"links.others[{k}].url"),
                }
                for k, o in enumerate(others)
            ],
        }
    except DataError as exc:
        raise DataError(f"the PR data file {path}: {exc}") from exc


def pr_data(job: Path, values: dict, data_file: Path) -> dict:
    data = session_data(data_file)
    landing, path = None, job / "outputs/landing.json"
    if path.is_file():
        layers = load_json(path)["layers"]
        landing = {
            "assessment": judgement_data(layers["judgement"]),
            "floor_usable": layers["floor"].get("status") == "usable",
            "floor_hits": floor_hits(layers["floor"].get("rules")),
        }
    return dict(data, landing=landing, plan_mode=values["plan_mode"], landing_mode=values["landing_mode"])


# --- the finished package ----------------------------------------------------


def package_problem(text: str, mode_line: str):
    """Why the plane could not read the finished package, or None: lines split at LF, an opener read
    once its line is stripped and a Mode line as it stands, as crates/rules reads them. An empty
    mode_line is a package of which no decision ran, which must hold none."""
    lines = text.split("\n")
    openers = [k + 1 for k, line in enumerate(lines) if line.strip().startswith(BINDINGS_OPEN)]
    if 3 not in openers:
        return "no binding list opener on the third line"
    if openers != [3]:
        return f"a binding list opener on line {next(k for k in openers if k != 3)}, beside the one on the third"
    modes = [line for line in lines if line.startswith(MODE_OPEN)]
    if not mode_line:
        return "a Mode line, though no decision ran" if modes else None
    if not modes:
        return "no Mode line"
    if len(modes) > 1:
        return f"{len(modes)} Mode lines"
    if modes != [mode_line]:
        return "a Mode line other than the script's"
    return None


def emit(data: dict) -> int:
    print(json.dumps(data, indent=2))
    return 0


def main(argv: list) -> int:
    command, args = argv[0] if argv else "", argv[1:]
    try:
        if command == "band" and len(args) == 1:
            print(band(args[0]))
        elif command == "tldr" and len(args) == 2:
            return emit(tldr_data(args[0], args[1]))
        elif command == "plan" and len(args) == 3:
            return emit(plan_data(Path(args[0]), args[1], load_json(Path(args[2]))))
        elif command == "design" and len(args) == 4:
            return emit(design_data(Path(args[0]), args[1], load_json(Path(args[2])), Path(args[3])))
        elif command == "decomposition" and len(args) == 2:
            return emit(decomposition_data(Path(args[0]), load_json(Path(args[1]))))
        elif command == "review" and len(args) == 2 and args[1] in REVIEW_KINDS:
            review_data(Path(args[0]), args[1])
        elif command == "pr" and len(args) == 3:
            return emit(pr_data(Path(args[0]), load_json(Path(args[1])), Path(args[2])))
        elif command == "check" and len(args) == 2:
            problem = package_problem(Path(args[0]).read_bytes().decode("utf-8"), args[1])
            if problem:
                sys.stderr.write(f"package.py: the package has {problem}\n")
                return 1
        else:
            sys.stderr.write(__doc__.split("\n\n")[1] + "\n")
            return 2
    except DataError as exc:
        sys.stderr.write(f"package.py: {exc}\n")
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
