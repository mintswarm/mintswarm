#!/usr/bin/env python3
"""Turn a review stage document into a GitHub PR review, and post it as the bee.

    fmt-review.py payload REVIEW_MD ISSUE ROUND ARTEFACT_URL OUT_JSON
    fmt-review.py post OUT_JSON PR
    fmt-review.py annotations REVIEW_MD OUT_JSON

`payload` writes {"body", "comments"} to OUT_JSON: a compact body (verdict line, criteria
checklist, the findings section `tool frontmatter render --key findings` prints, evidence and the
`### <id>` notes folded) and one inline comment for each finding of the frontmatter's `findings`
whose location is PATH:LINE. The findings are read only from the frontmatter, through `tool
frontmatter show` and `render` ($MSW_RUST_BIN when set, else runner-at-base.sh of this
checkout); a document the tool refuses, or that is not a review, is not posted. `post` posts the
body as a COMMENT review on PR, then each inline comment on the PR's head commit; a comment
GitHub cannot place on the diff is anchored to its file instead, and one it cannot place at all
is listed on stdout. Every GitHub call goes through bot-gh.sh of the checkout this file sits in.
`annotations` writes the `mintswarm/review` check's annotations to OUT_JSON, the list
`mintswarm-server check-run --annotations-file` takes: one for each frontmatter finding whose
location is PATH:LINE, at `failure` for a blocker, `warning` for a major and `notice` otherwise,
titled `<id> · <severity>` with the claim as its message. Findings that are `null` or absent are
none; a finding whose title or message has a line opening `<!-- mintswarm:`, which check-run's
marker guard refuses, is left out. It prints the counts written and skipped.
Exits 1 when the review cannot be posted or read, 2 on usage.
"""

import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
BOT_GH = ROOT / ".mintswarm" / "dogfood" / "github" / "bot-gh.sh"
ICON = {"pass": "✅", "changes_required": "🔁", "changes": "🔁"}
SEVERITY = {"blocker": "🛑", "major": "🟠", "minor": "🟡", "nit": "⚪"}
LEVEL = {"blocker": "failure", "major": "warning", "minor": "notice", "nit": "notice"}
MARKER = "<!-- mintswarm:"


def mark(verdict: str) -> str:
    verdict = verdict.lower()
    if verdict.startswith("met") or verdict == "yes":
        return "✅"
    if "partly" in verdict:
        return "🟡"
    return "❌"


def criteria(md: str) -> list:
    """The acceptance criteria table rows: (criterion, verdict, evidence)."""
    rows = []
    section = re.search(r"^## Acceptance criteria\s*\n(.*?)(?=^## )", md, re.M | re.S)
    for line in section.group(1).splitlines() if section else []:
        if not line.startswith("|") or re.match(r"^\|\s*-", line):
            continue
        cells = [c.strip() for c in line.strip().strip("|").split(" | ")]
        if len(cells) < 3 or cells[0].lower() in ("criterion", "acceptance criterion"):
            continue
        rows.append((cells[0], cells[1], " | ".join(cells[2:])))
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


def read_findings(path: str) -> tuple:
    """(the rendered findings section, the findings list) of the review document at path; raises
    ValueError when the tool refuses it or it is not a review."""
    shown = subprocess.run(runner("show", path), capture_output=True, text=True)
    if shown.returncode != 0:
        raise ValueError(f"tool frontmatter show refused {path}: {shown.stderr.strip()[:300]}")
    frontmatter = json.loads(shown.stdout)
    findings = frontmatter.get("findings") if isinstance(frontmatter, dict) else None
    if frontmatter.get("artefact") != "review" or not isinstance(findings, list):
        raise ValueError(f"{path} is not a review document with findings")
    rendered = subprocess.run(runner("render", path, "--key", "findings"), capture_output=True, text=True)
    if rendered.returncode != 0:
        raise ValueError(f"tool frontmatter render refused {path}: {rendered.stderr.strip()[:300]}")
    return rendered.stdout, findings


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


def annotations(findings) -> tuple:
    """(the check annotations, the count left out for a marker line) of a findings list; `None`
    is no findings."""
    written, skipped = [], 0
    for f in findings or []:
        if not isinstance(f, dict):
            continue
        location = re.match(r"^([^:\s]+):(\d+)$", str(f.get("location", "")))
        if not location or int(location.group(2)) < 1:
            continue
        title = f"{f.get('id')} · {f.get('severity')}"
        message = str(f.get("claim", "")) or title
        if any(line.strip().startswith(MARKER) for line in (title + "\n" + message).splitlines()):
            skipped += 1
            continue
        line = int(location.group(2))
        level = LEVEL.get(f.get("severity"), "notice")
        written.append({"path": location.group(1), "start_line": line, "end_line": line, "level": level,
                        "title": title, "message": message})  # fmt: skip
    return written, skipped


def payload(md: str, rendered: str, findings: list, issue: str, rnd: str, url: str) -> dict:
    """The review body and inline comments: rendered is the findings section the tool prints and
    findings the frontmatter's list; nothing here reads findings from the prose."""
    summary = re.search(r"^# .*\n\n(.+?)\n", after_frontmatter(md))
    verdict = re.search(r"^## Verdict\s*\n+(\S+)", md, re.M)
    verdict = verdict.group(1) if verdict else "?"
    rows = criteria(md)
    section = re.search(r"^## Findings\s*\n(.*?)(?=^## |\Z)", after_frontmatter(md), re.M | re.S)
    notes = re.search(r"^### .*", section.group(1), re.M | re.S) if section else None
    lines = [
        f"<!-- mintswarm: review round {rnd} -->",
        f"### {ICON.get(verdict, '⚠️')} Review round {rnd}: `{verdict}`",
        "",
        summary.group(1).strip() if summary else "",
        "",
    ]
    if rows:
        lines += ["**Acceptance criteria**", ""]
        for criterion, value, _ in rows:
            lines.append(f"- {mark(value)} {criterion} — *{value.split(';')[0].split('(')[0].strip()}*")
        lines.append("")
    lines += [rendered.rstrip("\n"), ""]
    details = []
    if rows:
        details += ["**Evidence per criterion**", ""] + [f"- **{c}** ({v}): {e}" for c, v, e in rows] + [""]
    if notes:
        details += [notes.group(0).strip(), ""]
    if details:
        lines += ["<details><summary>Evidence and notes</summary>", ""] + details + ["</details>", ""]
    lines.append(f"<sub>Review stage, round {rnd} of #{issue} · [full review]({url})</sub>")
    comments = []
    for f in findings:
        location = re.match(r"^([^:\s]+):(\d+)$", str(f.get("location", "")))
        if not location:
            continue
        body = f"{SEVERITY.get(f.get('severity'), '•')} **{f.get('id')} · {f.get('severity')}** (round {rnd}): "
        body += str(f.get("claim", ""))
        if f.get("evidence"):
            body += f"\n\n*Evidence:* {f['evidence']}"
        if f.get("suggested_fix"):
            body += f"\n\n*Fix:* {f['suggested_fix']}"
        comments.append({"path": location.group(1), "line": int(location.group(2)), "side": "RIGHT", "body": body})
    return {"body": "\n".join(lines), "comments": comments}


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


def main(argv: list) -> int:
    if argv[:1] == ["payload"] and len(argv) == 6:
        md_path, issue, rnd, url, out = argv[1:]
        try:
            rendered, findings = read_findings(md_path)
        except (OSError, ValueError) as exc:
            sys.stderr.write(f"fmt-review.py: {exc}\n")
            return 1
        review = payload(Path(md_path).read_text(), rendered, findings, issue, rnd, url)
        Path(out).write_text(json.dumps(review))
        print(f"inline comments: {len(review['comments'])}")
        return 0
    if argv[:1] == ["annotations"] and len(argv) == 3:
        try:
            found, skipped = annotations(read_frontmatter(argv[1]).get("findings"))
        except (OSError, ValueError) as exc:
            sys.stderr.write(f"fmt-review.py: {exc}\n")
            return 1
        Path(argv[2]).write_text(json.dumps(found))
        print(f"annotations: {len(found)}, skipped: {skipped}")
        return 0
    if argv[:1] == ["post"] and len(argv) == 3:
        return post(json.loads(Path(argv[1]).read_text()), argv[2])
    sys.stderr.write(__doc__.split("\n\n")[1] + "\n")
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
