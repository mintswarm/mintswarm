#!/usr/bin/env python3
"""The Pipeline state artefact's text, for the session skills; the msw-new-job skill owns it.

    pipeline-state.py new ISSUE BRANCH BASE EVENT   the first body, Status `Analysing`
    pipeline-state.py find                          the number of the `Pipeline state` artefact
    pipeline-state.py update STATUS EVENT           the body with a new Status and one history row

`find` reads the issue's artefact list (GitHub's JSON, one page or `--paginate` pages run
together) on stdin. `update` reads the body on stdin, rewrites the first `**Status:** ...;` to
`**Status:** STATUS;` and appends one history row `| <today in UTC> | EVENT |`. Each prints to
stdout and exits 1 when the input does not hold what it needs, 2 on usage.
"""

import json
import re
import sys
from datetime import datetime, timezone

NAME = "Pipeline state"
STATUS = re.compile(r"\*\*Status:\*\* [^;]*;")


def today() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%d")


def artefacts(text: str) -> list:
    """Every artefact in one or more JSON arrays run together, as `gh api --paginate` prints them."""
    decoder = json.JSONDecoder()
    found, index = [], 0
    while index < len(text):
        while index < len(text) and text[index].isspace():
            index += 1
        if index >= len(text):
            break
        page, index = decoder.raw_decode(text, index)
        found.extend(page if isinstance(page, list) else [page])
    return found


def main(argv: list) -> int:
    if argv[:1] == ["new"] and len(argv) == 5:
        issue, branch, base, event = argv[1:]
        print(f"# Pipeline state: #{issue}\n")
        print(f"**Status:** Analysing; branch `{branch}`, base `{base[:7]}`\n")
        print("| Date | Event |\n| --- | --- |")
        print(f"| {today()} | {event} |")
        return 0
    if argv == ["find"]:
        for item in artefacts(sys.stdin.read()):
            if isinstance(item, dict) and item.get("name") == NAME:
                print(item["number"])
                return 0
        return 1
    if argv[:1] == ["update"] and len(argv) == 3:
        status, event = argv[1:]
        body = sys.stdin.read()
        if not STATUS.search(body):
            return 1
        body = STATUS.sub(lambda _: f"**Status:** {status};", body, count=1).rstrip("\n")
        print(f"{body}\n| {today()} | {event} |")
        return 0
    sys.stderr.write(__doc__.split("\n\n")[1] + "\n")
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
