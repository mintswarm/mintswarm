#!/usr/bin/env python3
"""The data and the checks of the session's messages; the msw-message skill owns it.

    message.py stage DATA_FILE            the review stage whose cap applies to a review-cap message
    message.py data KIND DATA_FILE [CAP]  the data of a message of KIND, as JSON; CAP for review-cap only
    message.py check KIND DATA BODY       exit 1 unless the rendered BODY keeps what DATA quotes
    message.py equal BODY                 the comments on stdin whose text is BODY's: the newest and the count
    message.py edit LOGIN URL BODY        whether the comment at URL on stdin may become BODY: `same` or `edit ID`

The templates under .mintswarm/pipelines/templates/messages/ hold the wording; this file gathers the data.
Every key is always there, an absent value as null or [], since a strict render faults on a missing one.
KIND is `needs-input`, `review-cap`, `external-steps`, `qa-record`, `steer` or `glossary-replaced`, and
DATA_FILE the session's JSON file, whose keys SKILL.md describes. A path in it is read from the shell's
directory, and frontmatter only through `tool frontmatter show`.

- `stage` prints the stage, named as in the config (`plan-review`, `design-review`, `decomposition-review` or
  `review`), read from the saved review's title, and for an artefact review, on a second line, the
  `.mintswarm/job` directory that holds it; an artefact review outside a job is refused.
- A question, an answer and the maintainer's words keep their text: `quoted` makes each a block quote that a
  template prints with `raw`, on lines of its own. Text a model wrote goes through `plain` or `marked`, and
  the session's own Markdown is checked; these helpers are those of package.py and fmt-review.py.
- `check` refuses an empty body, any line that opens as a mintswarm marker, which only code may write, and, for
  a `qa-record` and a `steer`, a body in which a quoted block is missing or changed, or in which
  `preconditions.py` would not find a question.
- `equal` reads the pages of `gh api --paginate --slurp` and compares whole texts, a CRLF read as LF and
  trailing space trimmed. It prints nothing without an equal comment, else the number of them and the URL,
  the author and the time of the newest.
- `edit` reads the same pages and finds the comment whose `html_url` is URL, the Q&A record that the decision
  notes go into. It prints `same` when its text is BODY's, compared as `equal` compares, else `edit <its id>`.
  It exits 1 with the reason on stderr when no comment has that URL, when LOGIN did not write it, when its first
  line is not the steer marker, or when BODY is not its text with only decision notes added: after its lines,
  blank lines and lines `- filed as Decision #N`, each perhaps with a part label, `- q1-2: filed as Decision #8`.

Exits 2 on usage and on input that gives no data.
"""

import datetime
import importlib.util
import json
import re
import sys
from collections import Counter
from pathlib import Path

FORMATTER = Path(__file__).resolve().parents[1] / "msw-post-review" / "fmt-review.py"
TITLE = re.compile(r"# (?:(Plan|Design|Decomposition) review|Review) round ([1-9][0-9]*):")
# Wider than any reader's own comparison, so that no spacing or case of a marker gets past it.
MARKER_LINE = re.compile(r"[\s\ufeff]*<!--\s*mintswarm", re.I)
STEER = "<!-- mintswarm: steer -->"
DECISION_NOTE = re.compile(r"- (?:[A-Za-z0-9_.-]+: )?filed as Decision #[1-9][0-9]*")


def load_formatter():
    """fmt-review.py beside this skill, which loads package.py as its `P`."""
    spec = importlib.util.spec_from_file_location("msw_fmt_review", FORMATTER)
    module = importlib.util.module_from_spec(spec)
    sys.dont_write_bytecode = True
    spec.loader.exec_module(module)
    return module


F = load_formatter()
P = F.P


# --- exact text ------------------------------------------------------------


def quoted(value, key: str) -> str:
    """Text as a Markdown block quote that keeps it word for word, but for line ends, which become LF, and
    blank lines at its start and end. Text that could end a fold or hide what follows, or that holds a
    link reference definition, which is not shown itself, stands in a code fence no line of it closes.
    No line of the block opens as a marker, since each opens with `>`."""
    lines = value.splitlines() if isinstance(value, str) else []
    while lines and not lines[0].strip():
        lines.pop(0)
    while lines and not lines[-1].strip():
        lines.pop()
    if not lines:
        raise P.DataError(f"{key} is not a text")
    text = "\n".join(lines)
    if P.raw_problem(text):
        fence = "`" * max(3, 1 + max((len(run) for run in re.findall("`+", text)), default=0))
        lines = [fence, *lines, fence]
    return "\n".join(f"> {line}" if line else ">" for line in lines)


def quoted_question(value, key: str) -> str:
    if isinstance(value, str) and len(value.strip().splitlines()) > 1:
        raise P.DataError(f"{key} holds a line break")
    return quoted(value, key)


def question_of(block: str) -> str:
    """The question in a block of `quoted_question`: its one line, or the one between its fence lines."""
    lines = block.split("\n")
    return lines[len(lines) // 2][2:]


def quote_blocks(body: str) -> list:
    """The block quotes of a body: its runs of lines that open with `>`."""
    blocks, run = [], []
    for line in [*body.split("\n"), ""]:
        if line.startswith(">"):
            run.append(line)
        elif run:
            blocks.append("\n".join(run))
            run = []
    return blocks


def flat(text: str) -> str:
    """Text on one line, as `flat` of preconditions.py writes it."""
    return " ".join(text.split())


def body_problem(kind: str, data: dict, body: str):
    """Why the rendered body may not be posted, or None."""
    body = body.replace("\r\n", "\n")
    if not body.strip():
        return "is empty"
    for line in body.splitlines():
        if MARKER_LINE.match(line):
            return f"has a line that opens as a mintswarm marker, which only code writes: {line.strip()[:80]}"
    blocks = [data["words"]] if kind == "steer" else []
    if kind == "qa-record":
        blocks = [answer[key] for answer in data["answers"] for key in ("question", "answer")]
        for answer in data["answers"]:
            question = question_of(answer["question"])
            if flat(question) not in flat(body):
                return f"does not hold the question {question!r} word for word"
    missing = Counter(blocks) - Counter(quote_blocks(body))
    if missing:
        first = next(iter(missing)).split("\n")[0][:80]
        return f"does not print the quoted text {first!r} unchanged, on lines of its own"
    return None


# --- the session's data files ------------------------------------------------


def optional_text(data: dict, key: str):
    return P.session_text(data[key], key) if data.get(key) is not None else None


def artefact_path(value, key: str) -> Path:
    if not isinstance(value, str) or not value.strip():
        raise P.DataError(f"{key} is not a path")
    path = Path(value).resolve()
    if not path.is_file():
        raise P.DataError(f"{key} names no file: {path}")
    return path


def given(value, key: str) -> dict:
    """Who gave an answer or a decision, with the URL of the comment or the date in the session."""
    data = P.session_object(value, key, ("by",), ("url", "date"))
    if ("url" in data) == ("date" in data):
        raise P.DataError(f"{key} needs exactly one of url and date")
    by, date = P.plain(P.session_text(data["by"], f"{key}.by")), data.get("date")
    if "url" in data:
        return {"by": by, "url": P.session_url(data["url"], f"{key}.url"), "date": None}
    try:
        if not isinstance(date, str) or datetime.date.fromisoformat(date).isoformat() != date:
            raise ValueError
    except ValueError:
        raise P.DataError(f"{key}.date is no date YYYY-MM-DD") from None
    return {"by": by, "url": None, "date": date}


def link(value, key: str) -> dict:
    data = P.session_object(value, key, ("label", "url"))
    label = P.plain(P.session_text(data["label"], f"{key}.label"))
    return {"label": label, "url": P.session_url(data["url"], f"{key}.url")}


def about(data: dict):
    text = optional_text(data, "about")
    return P.plain(text) if text else None


# --- the messages ------------------------------------------------------------


def needs_input(data: dict) -> dict:
    data = P.session_object(data, "the file", ("artefact", "url"), ("reason",))
    path = artefact_path(data["artefact"], "artefact")
    frontmatter = P.artefact_frontmatter(path)
    questions, assumptions = P.questions_data(frontmatter.get("questions"))
    reason = optional_text(data, "reason")
    if not questions and reason is None:
        raise P.DataError(f"{path} holds no blocking question, and the file gives no reason")
    return {
        "kind": P.plain(frontmatter.get("artefact") or "artefact"),
        "url": P.session_url(data["url"], "url"),
        "reason": reason,
        "questions": questions,
        "assumptions": assumptions,
    }


def saved_review(value) -> tuple:
    """The path, the frontmatter, the kind (`plan`, `design`, `decomposition` or `code`) and the round of
    the saved review."""
    path = artefact_path(value, "review")
    frontmatter = P.artefact_frontmatter(path)
    prose = F.after_frontmatter(path.read_text(encoding="utf-8"))
    title = TITLE.match(prose)
    if frontmatter.get("artefact") != "review" or not title:
        raise P.DataError(f"{path} is no saved review: no title `# … review round N:`")
    return path, frontmatter, (title.group(1) or "code").lower(), int(title.group(2))


REVIEW_CAP_KEYS = (("review", "url"), ("recommendation", "reason"))


def review_stage(data: dict) -> str:
    data = P.session_object(data, "the file", *REVIEW_CAP_KEYS)
    path, _, kind, _ = saved_review(data["review"])
    if kind == "code":
        return "review"
    for parent in path.parents:
        if parent.name == "job" and parent.parent.name == ".mintswarm":
            return f"{kind}-review\n{parent}"
    raise P.DataError(f"{path} lies in no .mintswarm/job directory, so the base its cap is read at is not known")


def review_cap(data: dict, cap: str) -> dict:
    data = P.session_object(data, "the file", *REVIEW_CAP_KEYS)
    if not re.fullmatch(r"[1-9][0-9]*", cap):
        raise P.DataError(f"the review cap cannot be read: {cap!r} is no positive number")
    path, frontmatter, kind, rnd = saved_review(data["review"])
    findings = F.rows_of(frontmatter, "findings", str(path))
    recommendation = data.get("recommendation")
    if recommendation is not None:
        recommendation = P.session_object(recommendation, "recommendation", ("choice", "reason"))
        if recommendation["choice"] not in ("continue", "accept"):
            raise P.DataError("recommendation.choice is neither continue nor accept")
        reason = P.session_text(recommendation["reason"], "recommendation.reason")
        recommendation = {"choice": recommendation["choice"], "reason": reason}
    counts = Counter(str(finding.get("severity")) for finding in findings)
    ranks = [*F.SEVERITY, *sorted(set(counts) - set(F.SEVERITY))]
    return {
        "kind": kind,
        "round": rnd,
        "cap": int(cap),
        "url": P.session_url(data["url"], "url"),
        "recommendation": recommendation,
        "reason": optional_text(data, "reason"),
        "counts": [{"severity": F.marked(rank), "count": counts[rank]} for rank in ranks if counts[rank]],
        "findings": [F.finding_data(finding) for finding in findings],
    }


def step_data(value, key: str) -> dict:
    step = P.session_object(value, key, ("text",), ("details",))
    details = step.get("details")
    if details is not None:
        if not isinstance(details, str) or not details.strip():
            raise P.DataError(f"{key}.details is not a text")
        problem = P.raw_problem(details)
        if problem:
            raise P.DataError(f"{key}.details holds {problem}")
        details = details.strip("\r\n")
    return {"text": P.session_text(step["text"], f"{key}.text"), "details": details}


def external_steps(data: dict) -> dict:
    data = P.session_object(data, "the file", ("steps", "pr", "plan"))
    if not isinstance(data["steps"], list) or not data["steps"]:
        raise P.DataError("steps is not a list with a step")
    return {
        "steps": [step_data(step, f"steps[{k}]") for k, step in enumerate(data["steps"])],
        "pr": P.session_url(data["pr"], "pr"),
        "plan": P.session_url(data["plan"], "plan"),
    }


def answer_data(value, key: str) -> dict:
    """One answer with its question, given as text or read from a saved artefact by its id."""
    data = P.session_object(value, key, ("answer",), ("question", "artefact", "id"))
    if ("question" in data) == ("artefact" in data) or ("artefact" in data) != ("id" in data):
        raise P.DataError(f"{key} needs either question, or artefact and id")
    question = data.get("question")
    if "artefact" in data:
        path = artefact_path(data["artefact"], f"{key}.artefact")
        asked = P.artefact_frontmatter(path).get("questions") or []
        found = [q["question"] for q in asked if q.get("id") == data["id"]]
        if not found:
            raise P.DataError(f"{key}.id: {path} holds no question {data['id']!r}")
        question = found[0]
    return {
        "question": quoted_question(question, f"{key}.question"),
        "answer": quoted(data["answer"], f"{key}.answer"),
    }


def qa_record(data: dict) -> dict:
    data = P.session_object(data, "the file", ("answers", "answered"), ("about", "asked", "notes"))
    if not isinstance(data["answers"], list) or not data["answers"]:
        raise P.DataError("answers is not a list with an answer")
    return {
        "about": about(data),
        "asked": link(data["asked"], "asked") if data.get("asked") is not None else None,
        "answers": [answer_data(answer, f"answers[{k}]") for k, answer in enumerate(data["answers"])],
        "answered": given(data["answered"], "answered"),
        "notes": P.session_texts(data.get("notes") or [], "notes"),
    }


def steer(data: dict) -> dict:
    data = P.session_object(data, "the file", ("words", "given"), ("about", "decision"))
    return {
        "about": about(data),
        "words": quoted(data["words"], "words"),
        "given": given(data["given"], "given"),
        "decision": P.session_texts(data.get("decision") or [], "decision"),
    }


def glossary_replaced(data: dict) -> dict:
    return {"url": P.session_url(P.session_object(data, "the file", ("url",))["url"], "url")}


KINDS = {
    "needs-input": needs_input,
    "review-cap": review_cap,
    "external-steps": external_steps,
    "qa-record": qa_record,
    "steer": steer,
    "glossary-replaced": glossary_replaced,
}


# --- the same text a second time -----------------------------------------------


def comment_text(value) -> str:
    """A comment's text as `equal` compares it: a CRLF read as LF, trailing space trimmed."""
    return str(value or "").replace("\r\n", "\n").rstrip()


def all_comments(pages) -> list:
    """The comments of `gh api --paginate --slurp` pages."""
    if not isinstance(pages, list):
        raise P.DataError("the comments are not a list")
    return [comment for page in pages for comment in (page if isinstance(page, list) else [page])]


def equal_comments(pages, body: str) -> list:
    """The comments of `gh api --paginate --slurp` pages whose text is body, the newest last."""
    same = [comment for comment in all_comments(pages) if comment_text(comment["body"]) == comment_text(body)]
    return sorted(same, key=lambda comment: (comment["created_at"], comment["id"]))


def print_equal(body_path: str) -> int:
    same = equal_comments(json.load(sys.stdin), Path(body_path).read_bytes().decode("utf-8"))
    if same:
        newest = same[-1]
        author = (newest.get("user") or {}).get("login") or "a deleted user"
        print(f"{len(same)} {newest['html_url']} by {author} at {newest['created_at']}")
    return 0


# --- the decision notes added to a posted record ------------------------------------


class NotEditable(Exception):
    """Why the comment may not be edited into the body."""


def edit_target(pages, login: str, url: str, body: str) -> str:
    """`same` when the comment at url already has body's text, else `edit <its id>`; NotEditable unless it is
    login's, opens with the steer marker, and body is its text with only decision notes added."""
    found = [comment for comment in all_comments(pages) if comment.get("html_url") == url]
    if not found:
        raise NotEditable(f"no comment on it is at {url}")
    comment = found[0]
    author = str((comment.get("user") or {}).get("login") or "")
    if author.lower() != login.lower():
        raise NotEditable(f"the comment at {url} is by {author or 'a deleted user'}, not by {login}")
    old, new = comment_text(comment.get("body")), comment_text(body)
    if old.split("\n", 1)[0].strip() != STEER:
        raise NotEditable(f"the comment at {url} does not open with the steer marker, so it is no Q&A record")
    if old == new:
        return "same"
    before, after = old.split("\n"), new.split("\n")
    if after[: len(before)] != before:
        raise NotEditable(f"the render changes the text posted at {url}, which only decision notes may follow")
    for line in after[len(before) :]:
        if line.strip() and not DECISION_NOTE.fullmatch(line):
            raise NotEditable(f"the render adds a line that is no decision note: {line.strip()[:80]}")
    return f"edit {int(comment['id'])}"


def print_edit(login: str, url: str, body_path: str) -> int:
    try:
        print(edit_target(json.load(sys.stdin), login, url, Path(body_path).read_bytes().decode("utf-8")))
    except NotEditable as exc:
        sys.stderr.write(f"message.py: {exc}\n")
        return 1
    return 0


def main(argv: list) -> int:
    command, args = argv[0] if argv else "", argv[1:]
    try:
        if command == "stage" and len(args) == 1:
            print(review_stage(P.load_json(Path(args[0]))))
        elif command == "data" and len(args) >= 2 and args[0] in KINDS and len(args) == 2 + (args[0] == "review-cap"):
            return P.emit(KINDS[args[0]](P.load_json(Path(args[1])), *args[2:]))
        elif command == "check" and len(args) == 3 and args[0] in KINDS:
            body = Path(args[2]).read_bytes().decode("utf-8")
            problem = body_problem(args[0], P.load_json(Path(args[1])), body)
            if problem:
                sys.stderr.write(f"message.py: the message {problem}\n")
                return 1
        elif command == "equal" and len(args) == 1:
            return print_equal(args[0])
        elif command == "edit" and len(args) == 3:
            return print_edit(*args)
        else:
            sys.stderr.write(__doc__.split("\n\n")[1] + "\n")
            return 2
    except P.DataError as exc:
        where = f"the {args[0]} data file {args[1]}: " if command == "data" else ""
        sys.stderr.write(f"message.py: {where}{exc}\n")
        return 2
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as exc:
        sys.stderr.write(f"message.py: {exc!r}\n")
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
