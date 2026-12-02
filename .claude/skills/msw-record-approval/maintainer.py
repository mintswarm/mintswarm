#!/usr/bin/env python3
"""Record the maintainer's ruling in the plan approval decision record.

    maintainer.py DECISION_JSON RULING APPROVER TIME RECORD_URL

Appends a `maintainer` object, {`ruling`, `approver`, `time`, `agrees`, `record`}, as the record's
last key, `agrees` being whether RULING (`approved` or `rejected`) agrees with the record's
`judged_decision`, and writes the record back in Python's disk form, `json.dumps(record,
indent=2, ensure_ascii=False)` and a final newline (plan-approval/README.md, "Outcomes"). An
existing `maintainer` object is replaced. Prints the line the shadow-record comment gets.
Exits 1 when the record cannot be read, 2 on usage.
"""

import json
import sys
from pathlib import Path


def ruling_line(maintainer: dict) -> str:
    agrees = "agrees" if maintainer["agrees"] else "does not agree"
    return (
        f"Maintainer decision: {maintainer['ruling']} by `{maintainer['approver']}` at `{maintainer['time']}`, "
        f"which {agrees} with the judged decision ([record]({maintainer['record']}))."
    )


def main(argv: list) -> int:
    if len(argv) != 5 or argv[1] not in ("approved", "rejected"):
        sys.stderr.write(__doc__.split("\n\n")[1] + "\n")
        return 2
    path, ruling, approver, time, url = argv
    try:
        record = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        sys.stderr.write(f"maintainer.py: cannot read {path}: {exc}\n")
        return 1
    record.pop("maintainer", None)
    judged = record.get("judged_decision")
    agrees = (judged == "auto") == (ruling == "approved")
    record["maintainer"] = {"ruling": ruling, "approver": approver, "time": time, "agrees": agrees, "record": url}
    Path(path).write_text(json.dumps(record, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(ruling_line(record["maintainer"]))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
