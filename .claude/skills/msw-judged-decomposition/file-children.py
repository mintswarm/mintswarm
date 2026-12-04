#!/usr/bin/env python3
"""File the children of an approved decomposition as the bee (Session procedure, step 11).

    file-children.py PARENT DECOMPOSITION_MD MAP_JSON DECOMPOSITION_URL APPROVAL_URL BASE

Reads the `children:` yaml block of DECOMPOSITION_MD. Before each child it runs
`reclassify.py check-parent PARENT --base BASE` and stops on a non-zero exit. Each child is
created with the `mintswarm` label and one `component:<name>` label per component, its issue
type set by name from `tracker.kinds.<kind>.issue_type` in `.mintswarm/config.yaml` at BASE,
added as a sub-issue of its parent, and recorded in MAP_JSON (key to number), so a rerun files
only the children still missing. Then the blocked-by dependencies are added. Every GitHub call
goes through bot-gh.sh, and every script runs from the checkout this file sits in.

After its last tracker write, or when filing stops early (check-parent refusing or a call
failing), it records the links made so far, one `link_changed` each, with
`tool fact append --repo $MSW_REPO --issue N --base BASE` through the seam ($MSW_RUST_BIN tool
fact when set, else runner-at-base.sh fact) and the token its caller puts in MSW_TOKEN: on the
parent, `sub_issue` to each child filed in this run, at the child's created_at; on a blocked
issue, `blocked_by` to each blocker added in this run (an `already` answer records nothing), at
the time it was added. Every call runs; a failure is one stderr line.

Exits 1 when check-parent refuses or a call fails, after recording the links made before it, 2
on usage, 3 when everything was filed but a fact was not recorded.
"""

import json
import os
import re
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
GITHUB = ROOT / ".mintswarm" / "dogfood" / "github"
RUNNER_AT_BASE = ROOT / ".mintswarm" / "dogfood" / "runner-at-base.sh"
NOT_RECORDED = 3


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


def nanos(stamp: str) -> int:
    """GitHub's YYYY-MM-DDTHH:MM:SSZ as Unix nanoseconds."""
    moment = datetime.strptime(stamp, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    return int(moment.timestamp()) * 1_000_000_000


def link_fact(issue: str, kind: str, target: str, time: int) -> tuple:
    """The link_changed fact on ISSUE: a KIND link to TARGET, added at TIME."""
    repo = os.environ.get("MSW_REPO", "")
    fact = {
        "kind": "link_changed",
        "time": time,
        "attributes": {
            "mintswarm.provenance": "live",
            "mintswarm.provenance.source": "tool",
            "mintswarm.link.kind": kind,
            "mintswarm.link.target": f"github.com/{repo.lower()}#{target}",
            "mintswarm.link.op": "added",
        },
    }
    return issue, fact


def fact_command(args: list) -> list:
    """The seam: $MSW_RUST_BIN tool fact ARGS when MSW_RUST_BIN is set, else runner-at-base.sh fact ARGS."""
    rust = os.environ.get("MSW_RUST_BIN")
    if rust:
        return [rust, "tool", "fact"] + args
    return ["bash", str(RUNNER_AT_BASE), "fact"] + args


def record(facts: list, base: str) -> bool:
    """Appends each (issue, fact) through the seam; whether every call succeeded."""
    repo = os.environ.get("MSW_REPO")
    if facts and not repo:
        print("file-children.py: fact not recorded: MSW_REPO is not set", file=sys.stderr)
        return False
    recorded = True
    for issue, fact in facts:
        args = ["append", "--repo", repo, "--issue", issue, "--base", base, "--json", json.dumps(fact)]
        try:
            done = subprocess.run(fact_command(args), cwd=ROOT, capture_output=True, text=True, input="")
        except OSError as err:
            print(f"file-children.py: fact not recorded: #{issue}: {err}", file=sys.stderr)
            recorded = False
            continue
        if done.returncode != 0:
            detail = done.stderr.strip()[:200]
            print(f"file-children.py: fact not recorded: #{issue} {fact['attributes']['mintswarm.link.kind']}: {detail}",
                  file=sys.stderr)  # fmt: skip
            recorded = False
    return recorded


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


def file_all(children, numbers, types, parent, mapfile, link, approval, base, facts) -> int:
    """Files the missing children and their dependencies, adding a link fact to FACTS as each link is made."""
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
        created = json.loads(gh(*args, "--jq", "{number, id, created_at}").stdout)
        gh(
            "api",
            "-X",
            "POST",
            f"repos/{{owner}}/{{repo}}/issues/{par}/sub_issues",
            "-F",
            f"sub_issue_id={created['id']}",
        )
        facts.append(link_fact(par, "sub_issue", str(created["number"]), nanos(created["created_at"])))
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
            elif not done.returncode:
                now = int(datetime.now(timezone.utc).timestamp()) * 1_000_000_000
                facts.append(link_fact(blocked, "blocked_by", blocker, now))
    print("filed", parent, flush=True)
    return 0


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
    facts = []
    try:
        code = file_all(children, numbers, types, parent, mapfile, link, approval, base, facts)
    finally:
        # The links made so far are recorded on every path, a failed call's included.
        recorded = record(facts, base)
    if code:
        return code
    return 0 if recorded else NOT_RECORDED


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
