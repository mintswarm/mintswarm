#!/usr/bin/env python3
"""File the children of an approved decomposition as the bee (Session procedure, step 11).

    file-children.py PARENT DECOMPOSITION_MD MAP_JSON DECOMPOSITION_URL APPROVAL_URL BASE

Reads the `children:` yaml block of DECOMPOSITION_MD. Before each child it runs
`reclassify.py check-parent PARENT --base BASE` and stops on a non-zero exit. Each child is
created with the `mintswarm` label and one `component:<name>` label per component, its issue
type set by name from `tracker.kinds.<kind>.issue_type` in `.mintswarm/config.yaml` at BASE,
added as a sub-issue of its parent, and recorded in MAP_JSON (key to number), so a rerun files
only the children still missing. Then the blocked-by dependencies are added. Every GitHub call
goes through bot-gh.sh, and every script runs from the checkout this file sits in. Exits 1 when
check-parent refuses or a call fails, 2 on usage.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
GITHUB = ROOT / ".mintswarm" / "dogfood" / "github"


def gh(*args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run([str(GITHUB / "bot-gh.sh"), *args], capture_output=True, text=True, input="", check=check)


def issue_types(base: str) -> dict:
    text = subprocess.run(
        ["git", "-C", str(ROOT), "show", f"{base}:.mintswarm/config.yaml"], capture_output=True, text=True, check=True
    ).stdout
    kinds = yaml.safe_load(text)["tracker"]["kinds"]
    if kinds.get("source") != "issue_types":
        raise SystemExit("file-children.py: tracker.kinds.source is not issue_types")
    return {name: entry["issue_type"] for name, entry in kinds.items() if isinstance(entry, dict)}


def body(child: dict, parent: str, link: str, approval: str) -> str:
    deps = ", ".join(f"`{d}`" for d in child.get("depends_on") or []) or "none"
    par = str(child.get("parent", parent)).lstrip("#")
    text = (
        f"Child of #{par}, key `{child['key']}`, after: {deps}. The decomposition was approved under the "
        f"maintainer's judged-80 policy ({approval}). Decomposition: {link}\n\n"
        f"## Problem\n\n{child['problem'].strip()}\n\n"
        f"## Suggested approach\n\n{(child.get('approaches') or '').strip()}\n\n"
        f"## Non-goals\n\n{(child.get('non_goals') or '').strip()}\n"
    )
    criteria = child.get("acceptance_criteria") or []
    if criteria:
        text += "\n## Acceptance criteria\n\n" + "\n".join(f"{i + 1}. {c}" for i, c in enumerate(criteria)) + "\n"
    return text


def main(argv: list) -> int:
    if len(argv) != 6:
        sys.stderr.write(__doc__.split("\n\n")[1] + "\n")
        return 2
    parent, decomposition, mapfile, link, approval, base = argv
    block = re.search(r"```yaml\n(children:.*?)\n```", Path(decomposition).read_text(), re.S)
    if not block:
        sys.stderr.write("file-children.py: the decomposition has no children block\n")
        return 1
    children = yaml.safe_load(block.group(1))["children"]
    types = issue_types(base)
    try:
        numbers = json.loads(Path(mapfile).read_text())
    except (OSError, ValueError):
        numbers = {}
    for child in children:
        key = child["key"]
        if key in numbers:
            continue
        check = [sys.executable, "-I", str(GITHUB / "reclassify.py"), "check-parent", parent, "--base", base]
        if subprocess.run(check, cwd=ROOT).returncode != 0:
            sys.stderr.write(f"file-children.py: check-parent refused #{parent}; nothing more filed\n")
            return 1
        par = str(child.get("parent", parent)).lstrip("#")
        args = ["api", "-X", "POST", "repos/{owner}/{repo}/issues", "-f", f"title={child['title']}"]
        args += ["-f", f"body={body(child, parent, link, approval)}", "-f", f"type={types[child['kind']]}"]
        for label in ["mintswarm"] + [f"component:{c}" for c in child.get("components") or []]:
            args += ["-f", f"labels[]={label}"]
        created = json.loads(gh(*args, "--jq", "{number, id}").stdout)
        gh(
            "api",
            "-X",
            "POST",
            f"repos/{{owner}}/{{repo}}/issues/{par}/sub_issues",
            "-F",
            f"sub_issue_id={created['id']}",
        )
        numbers[key] = str(created["number"])
        Path(mapfile).write_text(json.dumps(numbers))
        print(key, created["number"], flush=True)
    for child in children:
        blocker_of = [numbers[child["key"]]]
        blockers = [numbers[d] for d in child.get("depends_on") or []]
        external = re.search(r"External dependencies:([^\n]*)", child["problem"])
        if external:
            blockers += re.findall(r"#(\d+)", external.group(1))
        pairs = [(blocker_of[0], b) for b in blockers] + [
            (str(b).lstrip("#"), blocker_of[0]) for b in child.get("blocks") or []
        ]
        for blocked, blocker in pairs:
            ident = gh("api", f"repos/{{owner}}/{{repo}}/issues/{blocker}", "--jq", ".id").stdout.strip()
            done = gh("api", "-X", "POST", f"repos/{{owner}}/{{repo}}/issues/{blocked}/dependencies/blocked_by",
                      "-F", f"issue_id={ident}", check=False)  # fmt: skip
            if done.returncode and "already" not in done.stderr:
                print(f"dependency not added: #{blocked} blocked by #{blocker}: {done.stderr[:120]}")
    print("filed", parent)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
