#!/usr/bin/env python3
"""Text for the plan approval package; the msw-plan-package skill owns it.

    package.py band ASSESSMENT     `<Band name> · <confidence>|<band>|<reason>`, or `unusable|unusable|`
    package.py tldr PLAN URL       the TL;DR comment for the plan artefact at URL
    package.py hits FLOOR_JSON     the floor's hit rules in code spans, or `clean`

`band` reads the assessment's json envelope. `tldr` takes the section right after the plan's
summary line when it is `## TL;DR` with three to six one-line `- ` bullets, none holding a URL,
an unpaired backtick, or, outside code spans, `@`, `<`, `>`, `](`, a bare `#N`, `owner/repo#N`,
`GH-N` or a 40-hex SHA; otherwise it says the plan has no usable TL;DR.
"""

import json
import re
import sys
from pathlib import Path

NAMES = {
    "blocked": "Blocked",
    "uncertain": "Uncertain",
    "needs-review": "Needs review",
    "likely-safe": "Likely safe",
    "safe": "Safe",
}


def band(path: str) -> str:
    match = re.search(r"^```json\n(.*?)\n```$", Path(path).read_text(), re.S | re.M)
    try:
        envelope = json.loads(match.group(1)) if match else None
    except ValueError:
        envelope = None
    if not isinstance(envelope, dict):
        return "unusable|unusable|"
    name = NAMES.get(envelope.get("band"), envelope.get("band"))
    reason = str(envelope.get("reason", "")).replace("|", "/")[:300]
    return f"{name} · {envelope.get('confidence')}|{envelope.get('band')}|{reason}"


def tldr(path: str, url: str) -> str:
    lines = Path(path).read_text().split("\n")
    heading = next((k for k, line in enumerate(lines) if line.startswith("## ")), None)
    bullets, ok = [], heading is not None and lines[heading].rstrip() == "## TL;DR"
    if ok:
        end = next((k for k in range(heading + 1, len(lines)) if lines[k].startswith("## ")), len(lines))
        bullets = [line for line in lines[heading + 1 : end] if line.strip()]
        ok = 3 <= len(bullets) <= 6 and all(line.startswith("- ") for line in bullets)
    for line in bullets if ok else []:
        bare = re.sub(r"`[^`]*`", "", line)
        if line.count("`") % 2 or re.search(r"://|www\.", line):
            ok = False
        elif re.search(r"@|<|>|\]\(|#\d|[\w.-]+/[\w.-]+#\d|GH-\d|\b[0-9a-f]{40}\b", bare):
            ok = False
    body = "\n".join(bullets) if ok else "The plan has no usable TL;DR."
    return f"### Plan TL;DR\n\n{body}\n\nFull plan: {url}"


def hits(path: str) -> str:
    rules = [r["rule"] for r in json.loads(Path(path).read_text())["rules"] if r["result"] == "hit"]
    return ", ".join(f"`{rule}`" for rule in rules) if rules else "clean"


def main(argv: list) -> int:
    if argv[:1] == ["band"] and len(argv) == 2:
        print(band(argv[1]))
    elif argv[:1] == ["tldr"] and len(argv) == 3:
        print(tldr(argv[1], argv[2]))
    elif argv[:1] == ["hits"] and len(argv) == 2:
        print(hits(argv[1]))
    else:
        sys.stderr.write(__doc__.split("\n\n")[1] + "\n")
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
