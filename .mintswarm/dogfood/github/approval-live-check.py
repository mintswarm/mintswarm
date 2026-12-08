#!/usr/bin/env python3
"""The file work of approval-live-check.sh, which keeps its tools free of heredocs.

    approval-live-check.py variants FIXTURES WORK RUN
    approval-live-check.py upload-json NAME SOURCE OUT
    approval-live-check.py number LIST NAME
    approval-live-check.py package SOURCE OUT REPO ISSUE SHADOW_URL PLAN_SHA PLAN_NUMBER
        ANALYSIS_SHA ANALYSIS_NUMBER DECISION_SHA DECISION_NUMBER
    approval-live-check.py served PAGES WORK PACKAGE_ID COMMAND_ID KEEPER

`variants` writes WORK/plan.c and WORK/analysis.c, the fixture plan and analysis each with a line
naming RUN, in canonical form (one final newline), and their upload variants: WORK/plan.upload
with CRLF line endings and WORK/analysis.upload without its final newline. `upload-json` writes
the `{"name", "body"}` request for SOURCE's bytes. `number` prints the number of the one artefact
in the listing LIST named NAME, and exits 1 when there are none or several. `package` writes the
fixture package with the digest line, binding list and links of the run. `served` writes, from
the issue's comment pages, the package and command bodies as GitHub serves them, the command's
created_at, and the one keeper `plan approved` record's body and URL; it exits 1 unless there is
exactly one such record. Exit 2 on bad arguments. Standard library only.
"""

import json
import re
import sys
from pathlib import Path


def variants(fixtures: Path, work: Path, run: str) -> None:
    for name in ("plan", "analysis"):
        text = (fixtures / f"{name}.md").read_text().rstrip("\r\n") + f"\n\nLive run {run}.\n"
        (work / f"{name}.c").write_bytes(text.encode())
    plan = (work / "plan.c").read_text()
    (work / "plan.upload").write_bytes(plan.replace("\n", "\r\n").encode())
    (work / "analysis.upload").write_bytes((work / "analysis.c").read_text().rstrip("\n").encode())


def upload_json(name: str, source: Path, out: Path) -> None:
    out.write_text(json.dumps({"name": name, "body": source.read_bytes().decode()}))


def number(listing: Path, name: str) -> int:
    items = json.loads(listing.read_text())
    if isinstance(items, dict):
        items = items.get("artifacts", [])
    found = [item["number"] for item in items if item.get("name") == name]
    if len(found) != 1:
        print(f"{len(found)} artefacts are named {name!r}", file=sys.stderr)
        return 1
    print(found[0])
    return 0


def package(source: Path, out: Path, repo: str, issue: str, shadow: str, *entries: str) -> None:
    plan, plan_number, analysis, analysis_number, decision, decision_number = entries
    lines = source.read_text().split("\n")
    lines[1] = f"Plan sha256: {plan}"
    text = "\n".join(lines)
    listed = f"plan {plan} {plan_number}\nanalysis {analysis} {analysis_number}\ndecision {decision} {decision_number}"
    text = re.sub(r"<!-- mintswarm: bindings\n.*?\n-->", f"<!-- mintswarm: bindings\n{listed}\n-->", text, flags=re.S)
    at = f"https://github.com/{repo}/issues/{issue}"
    text = text.replace("https://github.com/o/r/issues/7/artifacts/2", f"{at}/artifacts/{plan_number}")
    text = text.replace("https://github.com/o/r/issues/7/artifacts/3", f"{at}/artifacts/{decision_number}")
    text = text.replace("https://github.com/o/r/issues/7#issuecomment-69", shadow)
    out.write_bytes(text.encode())


def served(pages: Path, work: Path, package_id: int, command_id: int, keeper: str) -> int:
    items = [comment for page in json.loads(pages.read_text()) for comment in page]
    by_id = {comment["id"]: comment for comment in items}
    (work / "package.served").write_bytes(by_id[package_id]["body"].encode())
    (work / "command.served").write_bytes(by_id[command_id]["body"].encode())
    (work / "command.time").write_text(by_id[command_id]["created_at"])
    records = [
        comment
        for comment in items
        if comment["user"]["login"] == keeper and comment["body"].startswith("<!-- mintswarm: plan approved -->")
    ]
    if len(records) != 1:
        print(f"{len(records)} keeper records are on the issue", file=sys.stderr)
        return 1
    (work / "record.served").write_bytes(records[0]["body"].encode())
    (work / "record.url").write_text(records[0]["html_url"])
    return 0


def main(argv: list) -> int:
    command, args = (argv[0], argv[1:]) if argv else ("", [])
    if command == "variants" and len(args) == 3:
        variants(Path(args[0]), Path(args[1]), args[2])
        return 0
    if command == "upload-json" and len(args) == 3:
        upload_json(args[0], Path(args[1]), Path(args[2]))
        return 0
    if command == "number" and len(args) == 2:
        return number(Path(args[0]), args[1])
    if command == "package" and len(args) == 11:
        package(Path(args[0]), Path(args[1]), *args[2:])
        return 0
    if command == "served" and len(args) == 5:
        return served(Path(args[0]), Path(args[1]), int(args[2]), int(args[3]), args[4])
    print(__doc__.split("\n\n")[1], file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
