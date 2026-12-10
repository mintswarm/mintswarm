#!/usr/bin/env python3
"""File the children of an approved decomposition as the bee (Session procedure, step 11).

    file-children.py PARENT DECOMPOSITION_MD MAP_JSON DECOMPOSITION_URL APPROVAL_URL BASE

Reads the children from DECOMPOSITION_MD's frontmatter through the seam ($MSW_RUST_BIN tool
frontmatter show when set, else runner-at-base.sh frontmatter show), and stops with exit 1 when
the tool refuses it or a child has no single `### <key>` section under `## Children`. Each
child's issue body is the `Child of #PARENT, key …, after: …` line followed by its `### <key>`
section, verbatim but for its heading, with every heading of level 4 or deeper outside fenced
blocks shifted up two levels (`####` to `##`). Before each child it runs
`reclassify.py check-parent PARENT --base BASE` and stops on a non-zero exit. Each child is
created with every label in `tracker.ingest.trusted.labels` (none when the key is absent) and
one `component:<name>` label per component, its issue type set by name from
`tracker.kinds.<kind>.issue_type`, both read from `.mintswarm/config.yaml` at BASE,
recorded in MAP_JSON (key to number) as soon as it is created, so a rerun files only the
children still missing, and then added as a sub-issue of its parent. GitHub refuses that link
for a few seconds after the child is created, so a refused link is tried again after 2, 4, 8, 16
and 32 seconds; a rerun first links every filed child its parent does not list as a sub-issue. A child whose `existing` names an issue is not filed: it gets
no check-parent and no sub-issue link, and its number is recorded in MAP_JSON under its key, so
its blocked-by links, its own and those of the siblings that name it, are made on that issue.
Then the blocked-by dependencies are added: each child is blocked by the siblings its
`depends_on` names and by the issues its `external_waits` number.
Every GitHub call
goes through bot-gh.sh, and every script runs from the checkout this file sits in.

After its last tracker write, or when filing stops early (check-parent refusing or a call
failing), it records the links made so far, one `link_changed` each, with
`tool fact --worktree <this checkout> append --repo $MSW_REPO --issue N --base BASE` through the
seam ($MSW_RUST_BIN tool fact ... when set, else runner-at-base.sh fact ...) and the token its caller puts in MSW_TOKEN: on the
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
import time
from datetime import datetime, timezone
from pathlib import Path

import yaml

FENCE_RUN = re.compile(r"`{3,}|~{3,}")
HEADING = re.compile(r"(#+) ")
ROOT = Path(__file__).resolve().parents[3]
GITHUB = ROOT / ".mintswarm" / "dogfood" / "github"
RUNNER_AT_BASE = ROOT / ".mintswarm" / "dogfood" / "runner-at-base.sh"
NOT_RECORDED = 3
LINK_WAITS = (2, 4, 8, 16, 32)


def gh(*args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run([str(GITHUB / "bot-gh.sh"), *args], capture_output=True, text=True, input="", check=check)


def base_config(base: str) -> dict:
    """`.mintswarm/config.yaml` at BASE, parsed."""
    text = subprocess.run(
        ["git", "-C", str(ROOT), "show", f"{base}:.mintswarm/config.yaml"], capture_output=True, text=True, check=True
    ).stdout
    return yaml.safe_load(text)


def issue_types(config: dict) -> dict:
    kinds = config["tracker"]["kinds"]
    if kinds.get("source") != "issue_types":
        raise SystemExit("file-children.py: tracker.kinds.source is not issue_types")
    return {name: entry["issue_type"] for name, entry in kinds.items() if isinstance(entry, dict)}


def trusted_labels(config: dict) -> list:
    """The labels of `tracker.ingest.trusted.labels` in CONFIG, none when the key is absent."""
    trusted = ((config.get("tracker") or {}).get("ingest") or {}).get("trusted") or {}
    labels = trusted.get("labels") or []
    if not isinstance(labels, list) or not all(isinstance(label, str) and label for label in labels):
        raise SystemExit("file-children.py: tracker.ingest.trusted.labels is not a list of labels")
    return labels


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
    """The seam: `$MSW_RUST_BIN tool fact ...` with ARGS when MSW_RUST_BIN is set, else `runner-at-base.sh fact ...`."""
    rust = os.environ.get("MSW_RUST_BIN")
    if rust:
        return [rust, "tool", "fact"] + args
    return ["bash", str(RUNNER_AT_BASE), "fact"] + args


def frontmatter_command(path: str) -> list:
    """The seam: $MSW_RUST_BIN tool frontmatter show PATH when MSW_RUST_BIN is set, else runner-at-base.sh."""
    rust = os.environ.get("MSW_RUST_BIN")
    if rust:
        return [rust, "tool", "frontmatter", "show", path]
    return ["bash", str(RUNNER_AT_BASE), "frontmatter", "show", path]


def read_children(path: str) -> list:
    """The children of the decomposition's frontmatter; raises SystemExit(1) when the tool refuses it."""
    shown = subprocess.run(frontmatter_command(str(Path(path).resolve())), cwd=ROOT, capture_output=True, text=True)
    if shown.returncode != 0:
        detail = shown.stderr.strip()[:200]
        sys.stderr.write(f"file-children.py: the decomposition's frontmatter does not read: {detail}\n")
        raise SystemExit(1)
    frontmatter = json.loads(shown.stdout)
    if frontmatter.get("artefact") != "decomposition" or not frontmatter.get("children"):
        sys.stderr.write("file-children.py: the decomposition has no children in its frontmatter\n")
        raise SystemExit(1)
    return frontmatter["children"]


def headings(lines: list) -> list:
    """(index, level) of each heading outside fenced blocks."""
    found = []
    fence = None  # (character, length) of the open fence
    for i, line in enumerate(lines):
        stripped = line.lstrip(" \t")
        run = FENCE_RUN.match(stripped)
        if fence is not None:
            if (
                run
                and run.group()[0] == fence[0]
                and len(run.group()) >= fence[1]
                and not stripped[len(run.group()) :].strip()
            ):
                fence = None
            continue
        if run:
            fence = (run.group()[0], len(run.group()))
            continue
        heading = HEADING.match(line)
        if heading:
            found.append((i, len(heading.group(1))))
    return found


def sections(text: str) -> dict:
    """Each `### <key>` section under `## Children`, by key: its lines after the heading, with every heading of
    level 4 or deeper outside fences shifted up two levels. A key with several sections maps to None."""
    lines = [line[:-1] if line.endswith("\r") else line for line in text.split("\n")]
    marks = headings(lines)
    starts = [i for i, level in marks if level == 2 and lines[i].rstrip() == "## Children"]
    if len(starts) != 1:
        return {}
    end = next((i for i, level in marks if i > starts[0] and level <= 2), len(lines))
    inside = [(i, level) for i, level in marks if starts[0] < i < end]
    keyed = [i for i, level in inside if level == 3]
    found = {}
    for n, start in enumerate(keyed):
        stop = keyed[n + 1] if n + 1 < len(keyed) else end
        shifted = {i for i, level in inside if level >= 4 and start < i < stop}
        body = [lines[i][2:] if i in shifted else lines[i] for i in range(start + 1, stop)]
        key = lines[start][4:].strip()
        found[key] = None if key in found else "\n".join(body).strip() + "\n"
    return found


def record(facts: list, base: str) -> bool:
    """Appends each (issue, fact) through the seam; whether every call succeeded."""
    repo = os.environ.get("MSW_REPO")
    if facts and not repo:
        print("file-children.py: fact not recorded: MSW_REPO is not set", file=sys.stderr)
        return False
    recorded = True
    for issue, fact in facts:
        args = ["--worktree", str(ROOT), "append", "--repo", repo, "--issue", issue, "--base", base]
        args += ["--json", json.dumps(fact)]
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


def body(child: dict, section: str, parent: str, link: str, approval: str) -> str:
    deps = ", ".join(f"`{d}`" for d in child.get("depends_on") or []) or "none"
    return (
        f"Child of #{parent}, key `{child['key']}`, after: {deps}. The decomposition was approved under the "
        f"maintainer's judged-80 policy ({approval}). Decomposition: {link}\n\n" + section
    )


def link_sub_issue(parent: str, ident) -> None:
    """Adds the issue with id IDENT as a sub-issue of PARENT, trying again while GitHub refuses a new issue."""
    for wait in LINK_WAITS + (None,):
        done = gh("api", "-X", "POST", f"repos/{{owner}}/{{repo}}/issues/{parent}/sub_issues",
                  "-F", f"sub_issue_id={ident}", check=False)  # fmt: skip
        if not done.returncode:
            return
        if wait is None:
            raise subprocess.CalledProcessError(done.returncode, done.args, done.stdout, done.stderr)
        time.sleep(wait)


def link_filed(children, numbers, parent, facts) -> None:
    """Links each child an earlier run filed but did not link as a sub-issue of PARENT."""
    filed = [c for c in children if c["key"] in numbers and not c.get("existing")]
    if not filed:
        return
    listed = gh("api", "--paginate", f"repos/{{owner}}/{{repo}}/issues/{parent}/sub_issues", "--jq", ".[].number")
    linked = set(listed.stdout.split())
    for child in filed:
        number = numbers[child["key"]]
        if number in linked:
            continue
        found = json.loads(gh("api", f"repos/{{owner}}/{{repo}}/issues/{number}", "--jq", "{id, created_at}").stdout)
        link_sub_issue(parent, found["id"])
        facts.append(link_fact(parent, "sub_issue", number, nanos(found["created_at"])))
        print(child["key"], number, "linked", flush=True)


def file_all(children, bodies, numbers, types, labels, parent, mapfile, link, approval, base, facts) -> int:
    """Files the missing children and their dependencies, adding a link fact to FACTS as each link is made."""
    link_filed(children, numbers, parent, facts)
    for child in children:
        key = child["key"]
        if key in numbers:
            continue
        if child.get("existing"):
            numbers[key] = str(child["existing"])
            Path(mapfile).write_text(json.dumps(numbers))
            print(key, child["existing"], flush=True)
            continue
        check = [sys.executable, "-I", str(GITHUB / "reclassify.py"), "check-parent", parent, "--base", base]
        if subprocess.run(check, cwd=ROOT).returncode != 0:
            sys.stderr.write(f"file-children.py: check-parent refused #{parent}; nothing more filed\n")
            return 1
        args = ["api", "-X", "POST", "repos/{owner}/{repo}/issues", "-f", f"title={child['title']}"]
        args += ["-f", f"body={body(child, bodies[key], parent, link, approval)}", "-f", f"type={types[child['kind']]}"]
        for label in labels + [f"component:{c}" for c in child.get("components") or []]:
            args += ["-f", f"labels[]={label}"]
        created = json.loads(gh(*args, "--jq", "{number, id, created_at}").stdout)
        numbers[key] = str(created["number"])
        Path(mapfile).write_text(json.dumps(numbers))
        print(key, created["number"], flush=True)
        link_sub_issue(parent, created["id"])
        facts.append(link_fact(parent, "sub_issue", str(created["number"]), nanos(created["created_at"])))
    for child in children:
        blocked = numbers[child["key"]]
        blockers = [numbers[d] for d in child.get("depends_on") or []]
        blockers += [str(wait) for wait in child.get("external_waits") or []]
        for blocker in blockers:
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
    try:
        children = read_children(decomposition)
    except SystemExit as stop:
        return stop.code
    bodies = sections(Path(decomposition).read_text(encoding="utf-8"))
    missing = [child["key"] for child in children if not bodies.get(child["key"])]
    if missing:
        sys.stderr.write(f"file-children.py: no single '### <key>' section for {', '.join(missing)}\n")
        return 1
    config = base_config(base)
    types = issue_types(config)
    labels = trusted_labels(config)
    try:
        numbers = json.loads(Path(mapfile).read_text())
    except (OSError, ValueError):
        numbers = {}
    facts = []
    try:
        code = file_all(children, bodies, numbers, types, labels, parent, mapfile, link, approval, base, facts)
    finally:
        # The links made so far are recorded on every path, a failed call's included.
        recorded = record(facts, base)
    if code:
        return code
    return 0 if recorded else NOT_RECORDED


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
