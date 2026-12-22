#!/usr/bin/env python3
"""The data of the review texts, the human-review answer and the PR description, and the posts of a round;
the msw-post-review skill owns it.

    fmt-review.py review REVIEW_MD ISSUE ROUND       the data of a review round, as JSON
    fmt-review.py join DATA ROUND_MD TEXTS OUT       the round and its inline comments, for `post`
    fmt-review.py annotations DATA TEXTS OUT         the annotations of the check mintswarm/review
    fmt-review.py post OUT PR                        posts the round and its inline comments as the bee
    fmt-review.py answer ADDRESS_MD URL              the data of the answer to the human review at URL, as JSON
    fmt-review.py description DATA_FILE HANDOFF_MD   the data of a PR description, as JSON

The templates under .mintswarm/pipelines/templates/pull-request/ hold the wording; this file gathers the
data and writes the lines code reads back. Every key is always there, an absent value as null or [],
since a strict render faults on a missing one. Frontmatter is read only through `tool frontmatter show`
($MSW_RUST_BIN when set, else runner-at-base.sh of this checkout), and a refusal gives the tool's reason.

- `review`: `issue`, `round`, `verdict`, `summary`, `criteria` (the rows of the acceptance criteria
  table), `findings`, `located`, the findings whose location is PATH:LINE, with `path`, `line` and
  `claim_text`, the claim as plain text for an annotation, and `notes`, the `### <id>` notes. A document
  whose `findings` is no list is refused. The sections of the prose are found outside its code fences,
  so a heading the notes quote is none. A verdict that cannot stand beside the findings, which are in
  the frontmatter, is replaced and reported on stderr: without findings it is `pass`, and with a blocker
  `changes_required`.
- `join` takes the rendered round and the rendered findings ({"texts"}, what `tool template render
  --each review.located` prints). It writes the line `<!-- mintswarm: review round N -->` above the
  round and a first line such as `🟠 **F1 · major** (round 2)` above each finding, and prints
  `inline comments: N`. A finding whose id is not one capital letter and digits, the form
  crates/domain/src/review_threads.rs reads back, gets no inline comment and is reported on stderr.
- `annotations` takes the rendered annotations: each text's first line is the title and the rest the
  message, the title when there is no rest; the level is `failure` for a blocker, `warning` for a
  major and `notice` otherwise. It leaves out a finding whose line is below 1 and one with a line that
  opens `<!-- mintswarm:`, which check-run's marker guard refuses, and prints the counts written and skipped.
- `post` posts the body as a COMMENT review on PR, then each inline comment on the PR's head commit; a
  comment GitHub cannot place on the diff is anchored to its file instead, and one it cannot place at all
  is listed on stdout. Every GitHub call goes through bot-gh.sh of the checkout this file sits in.
- `answer`: `review` (URL, which must name a pull request review), `summary` and `responses`.
- `description`: from the session's JSON file DATA_FILE, `summary` (a text), `changes` (a list of texts) and
  the optional `notes` (a list of `title` and `text`, the text of any number of lines); from the saved
  handoff, the rows of its `verification`.

Text a model wrote goes through `marked`, which keeps the code spans that are code beyond doubt and
makes the rest plain, so the templates print it with `raw`. The reviewer's notes stay as written but for
a broken `<!-- mintswarm:`, and a template prints them only in a code fence. The text helpers and the
checks of the session's own Markdown are package.py's, of the msw-plan-package skill.

Exits 2 on usage and on input that gives no data, 1 when the round cannot be posted.
"""

import html
import importlib.util
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
BOT_GH = ROOT / ".mintswarm" / "dogfood" / "github" / "bot-gh.sh"
PACKAGE = Path(__file__).resolve().parents[1] / "msw-plan-package" / "package.py"
SEVERITY = {"blocker": "🛑", "major": "🟠", "minor": "🟡", "nit": "⚪"}
LEVEL = {"blocker": "failure", "major": "warning", "minor": "notice", "nit": "notice"}
MARKER = "<!-- mintswarm:"
VERDICTS = ("pass", "changes_required", "changes")
LOCATION = re.compile(r"([^:\s]+):([0-9]+)")
FINDING_ID = re.compile(r"[A-Z][0-9]+")
COMMIT = re.compile(r"[0-9a-f]{7,40}")
HUMAN_REVIEW = re.compile(r"https://[^\s()<>]+#pullrequestreview-[0-9]+")
# What opens a Markdown block at the start of a line, where the templates may put a text.
BLOCK = re.compile(r"[#~+*_=-]|[0-9]{1,9}[.)]")


def load_package():
    """package.py beside this skill."""
    spec = importlib.util.spec_from_file_location("msw_package", PACKAGE)
    module = importlib.util.module_from_spec(spec)
    sys.dont_write_bytecode = True
    spec.loader.exec_module(module)
    return module


P = load_package()


# --- text ----------------------------------------------------------------


def one_line(text) -> str:
    """Text on one line, without control or format characters."""
    return " ".join(P.literal(" ".join(str(text).split())).split())


def marked(text) -> str:
    """Text a model wrote as one line of Markdown: its code spans, and the rest plain.

    The spans are kept only when every backtick belongs to a plain pair: an even number of them, no two
    touching and none after a backslash. Outside them every form GitHub links is broken, and HTML and
    `$` maths are escaped, so nothing Markdown reads before a code span is left to take in a backtick.
    In any other text each backtick is escaped too, and it has no span."""
    parts = one_line(text).split("`")
    spans = len(parts) % 2 == 1 and "" not in parts[1:-1] and not any(part.endswith("\\") for part in parts[:-1])
    for k in range(0, len(parts), 2 if spans else 1):
        part = P.LINKED.sub(lambda m: m.group(0) + P.ZERO_WIDTH_SPACE, parts[k])
        parts[k] = html.escape(part, quote=False).replace("$", "&#36;")
    line = ("`" if spans else "&#96;").join(parts)
    return P.ZERO_WIDTH_SPACE + line if BLOCK.match(line) else line


def marked_or_none(text):
    """`marked`, or None for an absent or blank text."""
    return marked(text) if text is not None and str(text).strip() else None


def unmarked(text: str) -> str:
    """Text with no line that opens as a mintswarm marker, which readers find also in a code fence."""
    return re.sub(r"<!--(?=\s*mintswarm)", "<!--" + P.ZERO_WIDTH_SPACE, text, flags=re.I)


# --- documents -------------------------------------------------------------


def criterion_data(criterion: str, verdict: str, evidence: str) -> dict:
    lower = verdict.lower()
    met = "yes" if lower.startswith("met") or lower == "yes" else "partly" if "partly" in lower else "no"
    return {
        "criterion": marked(criterion),
        "verdict": marked(verdict.split(";")[0].split("(")[0].strip()),
        "verdict_full": marked(verdict),
        "evidence": marked(evidence),
        "met": met,
    }


def without_fences(md: str) -> str:
    """The prose with every line of a code fence blanked by as many spaces, so places in it stay the
    same. A fence opens and closes as in CommonMark: up to three spaces, then three or more backticks
    or tildes, closed by as many or more of the same, or by the end of the text."""
    fence, lines = None, []
    for line in md.split("\n"):
        if fence is None:
            opens = re.match(r" {0,3}(`{3,}(?=[^`]*$)|~{3,})", line)
            fence = opens.group(1) if opens else None
            lines.append(" " * len(line) if opens else line)
            continue
        closes = re.fullmatch(r" {0,3}(`{3,}|~{3,})[ \t]*", line)
        if closes and closes.group(1)[0] == fence[0] and len(closes.group(1)) >= len(fence):
            fence = None
        lines.append(" " * len(line))
    return "\n".join(lines)


def section(md: str, name: str) -> tuple:
    """The text of the section `## <name>`, and the same text without its code fences."""
    bare = without_fences(md)
    found = re.search(rf"^## {name}[ \t]*$(.*?)(?=^## |\Z)", bare, re.M | re.S)
    return (md[found.start(1) : found.end(1)], found.group(1)) if found else ("", "")


def criteria(md: str) -> list:
    """The rows of the acceptance criteria table, a `\\|` in a cell read as a plain bar."""
    rows = []
    for line in section(md, "Acceptance criteria")[1].splitlines():
        if not line.startswith("|") or re.match(r"^\|\s*-", line):
            continue
        cells = [c.strip().replace("\\|", "|") for c in line.strip().strip("|").split(" | ")]
        if len(cells) < 3 or cells[0].lower() in ("criterion", "acceptance criterion"):
            continue
        rows.append(criterion_data(cells[0], cells[1], " | ".join(cells[2:])))
    return rows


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


def runner(*args: str) -> list:
    """`tool frontmatter ARGS`: $MSW_RUST_BIN when set, else runner-at-base.sh of this checkout."""
    binary = os.environ.get("MSW_RUST_BIN", "")
    if binary:
        return [binary, "tool", "frontmatter", *args]
    return ["bash", str(ROOT / ".mintswarm" / "dogfood" / "runner-at-base.sh"), "frontmatter", *args]


def read_frontmatter(path: str) -> dict:
    """The frontmatter of the document at path, through `tool frontmatter show`; raises ValueError
    when the tool refuses it or it is not a mapping."""
    shown = subprocess.run(runner("show", path), capture_output=True, text=True)
    if shown.returncode != 0:
        raise ValueError(f"tool frontmatter show refused {path}: {shown.stderr.strip()[:300]}")
    frontmatter = json.loads(shown.stdout)
    if not isinstance(frontmatter, dict):
        raise ValueError(f"{path} has no frontmatter mapping")
    return frontmatter


def document(path: str, kind: str) -> tuple:
    """The frontmatter and the prose of the saved document of `kind` at path."""
    frontmatter = read_frontmatter(path)
    if frontmatter.get("artefact") != kind:
        raise P.DataError(f"{path} is no {kind} document")
    return frontmatter, after_frontmatter(Path(path).read_text(encoding="utf-8"))


def rows_of(frontmatter: dict, key: str, path: str) -> list:
    rows = frontmatter.get(key)
    if not isinstance(rows, list) or not all(isinstance(row, dict) for row in rows):
        raise P.DataError(f"{path} holds no list {key}")
    return rows


def summary_of(prose: str):
    """The first line under the title."""
    found = re.search(r"^# .*\n\n(.+?)\n", prose)
    return marked_or_none(found.group(1)) if found else None


# --- the review round ---------------------------------------------------------


def finding_data(finding: dict) -> dict:
    place = str(finding.get("location") or "")
    return {
        "id": marked(finding.get("id")),
        "severity": marked(finding.get("severity")),
        "location": marked(f"`{place}`" if LOCATION.fullmatch(place) and "`" not in place else place),
        "claim": marked(finding.get("claim") or ""),
        "evidence": marked_or_none(finding.get("evidence")),
        "suggested_fix": marked_or_none(finding.get("suggested_fix")),
        "route": marked_or_none(finding.get("route")),
    }


def verdict_of(md: str, findings: list, path: str):
    """The first word of the verdict section, or None without one; one that contradicts the findings
    gives way to the verdict they leave no doubt about."""
    words = section(md, "Verdict")[1].split()
    if not words:
        return None
    certain = None
    if not findings:
        certain = "pass"
    elif any(finding.get("severity") == "blocker" for finding in findings):
        certain = "changes_required"
    if certain and words[0] in VERDICTS and (words[0] == "pass") != (certain == "pass"):
        sys.stderr.write(
            f"fmt-review.py: {path} says {words[0]}, but its findings mean {certain}; shown as {certain}\n"
        )
        return certain
    return words[0]


def notes_of(md: str):
    """The `### <id>` notes of the findings section, or None."""
    text, bare = section(md, "Findings")
    first = re.search(r"^### ", bare, re.M)
    return unmarked(text[first.start() :].strip()) if first else None


def located_data(finding: dict):
    """A finding with its place in the diff, or None without a PATH:LINE location."""
    place = LOCATION.fullmatch(str(finding.get("location") or ""))
    if not place:
        return None
    claim_text = one_line(finding.get("claim") or "")
    return dict(finding_data(finding), path=place.group(1), line=int(place.group(2)), claim_text=claim_text)


def review_data(path: str, issue: str, rnd: str) -> dict:
    frontmatter, prose = document(path, "review")
    findings = rows_of(frontmatter, "findings", path)
    return {
        "issue": int(issue),
        "round": int(rnd),
        "verdict": marked_or_none(verdict_of(prose, findings, path)),
        "summary": summary_of(prose),
        "criteria": criteria(prose),
        "findings": [finding_data(f) for f in findings],
        "located": [found for found in (located_data(f) for f in findings) if found],
        "notes": notes_of(prose),
    }


def bodies(path: str, located: list) -> list:
    """The texts of a render over each located finding, in the findings' order."""
    texts = P.load_json(Path(path)).get("texts")
    if not isinstance(texts, list) or len(texts) != len(located):
        raise P.DataError(f"{path} does not hold one text for each of the {len(located)} located findings")
    return [text["body"] for text in texts]


def joined(data: dict, text: str, texts: list) -> dict:
    """The round and its inline comments, each below the line code reads back; a finding whose id that
    line cannot carry is in the round only."""
    comments = []
    for finding, body in zip(data["located"], texts):
        if not FINDING_ID.fullmatch(finding["id"]):
            where = f"{finding['path']}:{finding['line']}"
            sys.stderr.write(f"fmt-review.py: no inline comment for {finding['id']} at {where}: "
                             "its id is not one capital letter and digits\n")  # fmt: skip
            continue
        icon = SEVERITY.get(finding["severity"], "•")
        first = f"{icon} **{finding['id']} · {finding['severity']}** (round {data['round']})"
        comments.append({"path": finding["path"], "line": finding["line"], "side": "RIGHT",
                         "body": f"{first}\n\n{body.strip()}"})  # fmt: skip
    return {"body": f"{MARKER} review round {data['round']} -->\n{text.strip()}", "comments": comments}


def annotations(located: list, texts: list) -> tuple:
    """The check annotations, and the count of located findings left out."""
    written = []
    for finding, body in zip(located, texts):
        title, _, message = body.strip().partition("\n")
        if finding["line"] < 1 or any(line.strip().startswith(MARKER) for line in body.splitlines()):
            continue
        level = LEVEL.get(finding["severity"], "notice")
        written.append({"path": finding["path"], "start_line": finding["line"], "end_line": finding["line"],
                        "level": level, "title": title.strip(), "message": message.strip() or title.strip()})  # fmt: skip
    return written, len(located) - len(written)


# --- the answer and the description -----------------------------------------------


def answer_data(path: str, url: str) -> dict:
    if not HUMAN_REVIEW.fullmatch(P.session_url(url, "the human review")):
        raise P.DataError("the human review is no URL of a pull request review, https://…#pullrequestreview-N")
    frontmatter, prose = document(path, "address")
    responses = []
    for row in rows_of(frontmatter, "responses", path):
        commit = str(row.get("commit") or "")
        responses.append(
            {
                "finding": marked(row.get("finding")),
                "response": marked(row.get("response")),
                "commit": commit if COMMIT.fullmatch(commit) else None,
                "detail": marked_or_none(row.get("detail")),
            }
        )
    return {"review": url, "summary": summary_of(prose), "responses": responses}


def note_data(note, key: str) -> dict:
    note = P.session_object(note, key, ("title", "text"))
    text = note["text"]
    if not isinstance(text, str) or not text.strip():
        raise P.DataError(f"{key}.text is not a text")
    problem = P.raw_problem(text)
    if problem:
        raise P.DataError(f"{key}.text holds {problem}")
    return {"title": P.session_text(note["title"], f"{key}.title"), "text": text.strip("\r\n")}


def description_data(data_file: str, handoff: str) -> dict:
    try:
        data = P.session_object(P.load_json(Path(data_file)), "the file", ("summary", "changes"), ("notes",))
        notes = data.get("notes", [])
        if not isinstance(notes, list):
            raise P.DataError("notes is not a list")
        written = {
            "summary": P.session_text(data["summary"], "summary"),
            "changes": P.session_list(data["changes"], "changes"),
            "notes": [note_data(note, f"notes[{k}]") for k, note in enumerate(notes)],
        }
    except P.DataError as exc:
        raise P.DataError(f"the description data file {data_file}: {exc}") from exc
    frontmatter, _ = document(handoff, "handoff")
    rows = rows_of(frontmatter, "verification", handoff)
    verification = [{key: marked(row.get(key) or "") for key in ("criterion", "evidence")} for row in rows]
    return dict(written, verification=verification)


# --- the posts ---------------------------------------------------------------


def gh(args: list, data: dict = None) -> subprocess.CompletedProcess:
    text = json.dumps(data) if data is not None else ""
    return subprocess.run([str(BOT_GH), *args], input=text, capture_output=True, text=True)


def post(review: dict, pr: str) -> int:
    done = gh(["api", "-X", "POST", f"repos/{{owner}}/{{repo}}/pulls/{pr}/reviews", "--input", "-"],
              {"body": review["body"], "event": "COMMENT"})  # fmt: skip
    if done.returncode != 0:
        sys.stderr.write(f"fmt-review.py: the review was not posted on PR #{pr}\n")
        return 1
    print(f"posted the review on PR #{pr}")
    head = gh(["api", f"repos/{{owner}}/{{repo}}/pulls/{pr}", "--jq", ".head.sha"]).stdout.strip()
    missed = []
    for comment in review["comments"]:
        where = f"{comment['path']}:{comment['line']}"
        inline = dict(comment, commit_id=head)
        if (
            gh(
                ["api", "-X", "POST", f"repos/{{owner}}/{{repo}}/pulls/{pr}/comments", "--input", "-"], inline
            ).returncode
            == 0
        ):
            print(f"inline {where}")
            continue
        anchored = {k: v for k, v in inline.items() if k not in ("line", "side")}
        anchored["subject_type"] = "file"
        anchored["body"] = f"(line {comment['line']}, outside the diff) {comment['body']}"
        if (
            gh(
                ["api", "-X", "POST", f"repos/{{owner}}/{{repo}}/pulls/{pr}/comments", "--input", "-"], anchored
            ).returncode
            == 0
        ):
            print(f"file-level {where}")
        else:
            missed.append(where)
    if missed:
        print("not placed: " + " ".join(missed))
    return 0


def join(data_path: str, round_path: str, texts_path: str, out: str) -> int:
    data = P.load_json(Path(data_path))
    review = joined(data, Path(round_path).read_text(encoding="utf-8"), bodies(texts_path, data["located"]))
    Path(out).write_text(json.dumps(review))
    print(f"inline comments: {len(review['comments'])}")
    return 0


def annotate(data_path: str, texts_path: str, out: str) -> int:
    located = P.load_json(Path(data_path))["located"]
    written, skipped = annotations(located, bodies(texts_path, located))
    Path(out).write_text(json.dumps(written))
    print(f"annotations: {len(written)}, skipped: {skipped}")
    return 0


COMMANDS = {
    "review": (3, lambda *args: P.emit(review_data(*args))),
    "join": (4, join),
    "annotations": (3, annotate),
    "post": (2, lambda out, pr: post(json.loads(Path(out).read_text()), pr)),
    "answer": (2, lambda *args: P.emit(answer_data(*args))),
    "description": (2, lambda *args: P.emit(description_data(*args))),
}


def main(argv: list) -> int:
    count, command = COMMANDS.get(argv[0] if argv else "", (None, None))
    if count is None or len(argv) != count + 1:
        sys.stderr.write(__doc__.split("\n\n")[1] + "\n")
        return 2
    try:
        return command(*argv[1:])
    except (OSError, ValueError, P.DataError) as exc:
        sys.stderr.write(f"fmt-review.py: {exc}\n")
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
