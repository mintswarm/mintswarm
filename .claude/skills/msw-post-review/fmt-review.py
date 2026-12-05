#!/usr/bin/env python3
"""Turn a review stage document into a GitHub PR review, and post it as the bee.

    fmt-review.py payload REVIEW_MD ISSUE ROUND ARTEFACT_URL OUT_JSON
    fmt-review.py post OUT_JSON PR

`payload` writes {"body", "comments"} to OUT_JSON: a compact body (verdict line, criteria
checklist, findings list, evidence folded) and one inline comment for each finding whose
location is PATH:LINE. `post` posts the body as a COMMENT review on PR, then each inline
comment on the PR's head commit; a comment GitHub cannot place on the diff is anchored to its
file instead, and one it cannot place at all is listed on stdout. Every GitHub call goes
through bot-gh.sh of the checkout this file sits in. Exits 1 when the review cannot be posted,
2 on usage.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
BOT_GH = ROOT / ".mintswarm" / "dogfood" / "github" / "bot-gh.sh"
ICON = {"pass": "✅", "changes_required": "🔁", "changes": "🔁"}
SEVERITY = {"blocker": "🛑", "major": "🟠", "minor": "🟡", "nit": "⚪"}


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


def payload(md: str, issue: str, rnd: str, url: str) -> dict:
    summary = re.search(r"^# .*\n\n(.+?)\n", after_frontmatter(md))
    verdict = re.search(r"^## Verdict\s*\n+(\S+)", md, re.M)
    verdict = verdict.group(1) if verdict else "?"
    rows = criteria(md)
    block = re.search(r"```yaml\n(findings:.*?)```", md, re.S)
    findings = ((yaml.safe_load(block.group(1)) or {}).get("findings") or []) if block else []
    notes = re.search(r"^## Findings\s*\n.*?```\s*\n(.*?)(?=^## Verdict)", md, re.M | re.S)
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
    if findings:
        lines += ["**Findings**", ""]
        for f in findings:
            lines.append(
                f"- {SEVERITY.get(f.get('severity'), '•')} **{f.get('id')} · {f.get('severity')}** · "
                f"`{f.get('location', '')}`: {f.get('claim', '')}"
            )
            if f.get("suggested_fix"):
                lines.append(f"  - *Fix:* {f['suggested_fix']}")
        lines.append("")
    details = []
    if rows:
        details += ["**Evidence per criterion**", ""] + [f"- **{c}** ({v}): {e}" for c, v, e in rows] + [""]
    if notes and notes.group(1).strip():
        details += [notes.group(1).strip(), ""]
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
        review = payload(Path(md_path).read_text(), issue, rnd, url)
        Path(out).write_text(json.dumps(review))
        print(f"inline comments: {len(review['comments'])}")
        return 0
    if argv[:1] == ["post"] and len(argv) == 3:
        return post(json.loads(Path(argv[1]).read_text()), argv[2])
    sys.stderr.write(__doc__.split("\n\n")[1] + "\n")
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
