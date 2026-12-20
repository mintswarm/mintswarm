#!/usr/bin/env python3
"""Capture `landing/decision.py` on a fixture repository, as `tool landing-decision`'s parity fixture.

Usage: landing_decision_capture.py OUT

MSW_RUST_BIN must name a built mintswarm-runner: the floors and the judgement read frontmatter through its
`tool frontmatter show`, and get the path made absolute.

Builds the repository RECIPE declares in a temporary directory outside the repository, with git plumbing
only (`hash-object`, `update-index --cacheinfo` into a temporary index, `write-tree` and `commit-tree`) under
fixed identities and dates, so its commit ids do not depend on the machine. A root commit holds the library
and the project setup file, which every commit keeps; for each landing mode a base commit on it adds the
config in that mode, and a head commit on that base edits the library and adds a file. Then, for each case of CASES, it writes the plan, the facts and the landing
document into that repository's worktree, runs `.mintswarm/dogfood/landing/floor.py` there to write the
floor's verdict (unless the case has none), and runs `.mintswarm/dogfood/landing/decision.py`. OUT gets one
JSON object per line:

- `{"kind": "recipe", "branch", "commits"}`: the recipe, each commit with its parents (indices of earlier
  commits), time, message bytes, files (`{"path", "mode", "bytes"}`) and the commit id the plumbing gave;
- `{"kind": "case", "name", "argv", "files", "exit", "stdout", "stderr", "record"}`: one run of
  `decision.py`, `argv` its arguments, `files` every file in the worktree's `cases/` and `.mintswarm/job/`
  before it ran (`{"path", "bytes"}`), the floor's verdict included, `exit` its exit code, `stdout` and
  `stderr` what it printed, and `record` the whole text of the `landing.json` it wrote, or null.

Bytes are `{"utf8": text}`, or `{"hex": digits}` when they are not valid UTF-8. The config is valid both for
the Python floors and for the repository config schema the Rust tool loads.

It reads `.mintswarm/dogfood/` and never modifies it; it needs git and yq. Run it with
PYTHONDONTWRITEBYTECODE=1. Two runs write the same bytes.

No crate test runs it: the committed `tests/fixtures/landing_decision.jsonl` is the Rust tests' frozen
expected output.
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
LANDING = ROOT / ".mintswarm" / "dogfood" / "landing"
FLOOR = LANDING / "floor.py"
DECISION = LANDING / "decision.py"
IDENTITY = {
    "GIT_AUTHOR_NAME": "Ada Lovelace",
    "GIT_AUTHOR_EMAIL": "ada@example.com",
    "GIT_COMMITTER_NAME": "Ada Lovelace",
    "GIT_COMMITTER_EMAIL": "ada@example.com",
}
LIB = "crates/core/src/lib.rs"
NEW = "crates/core/src/new.rs"
PLAN = "cases/plan.md"
FACTS = "cases/facts.json"
DOCUMENT = ".mintswarm/job/outputs/landing.md"
VERDICT = ".mintswarm/job/outputs/landing-floor.json"
MODES = ["judged", "shadow", "dangerously-auto", "human"]
# The project setup file every commit holds, which `tool landing-decision` reads at the base: the
# fixture repository on `master`, with both locations at the in-tree definitions directory.
SETUP_FILE = ".mintswarm/dogfood/project-setup.yaml"
SETUP = b"""\
project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: master }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: master, path: .mintswarm }
  settings: { repo: acme/widgets, ref: master, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
"""


def config(mode: str) -> str:
    return f"""\
components:
  core:
    paths: ["crates/core/**"]
pipeline:
  agent:
    harness: claude
    model: opus
    effort: high
  plan:
    approval:
      mode: shadow
  non_production: ["**/tests/**"]
  gates:
    run:
      - name: lint
        command: "scripts/lint.sh"
  plan-review: {{ max_rounds: 3 }}
  design-review: {{ max_rounds: 3 }}
  decomposition-review: {{ max_rounds: 3 }}
  review: {{ max_rounds: 5 }}
  landing:
    agent: {{ model: sonnet }}
    mode: {mode}
    min_confidence: 90
    footprint: {{ lines_factor: 1.15 }}
"""


def recipe() -> dict:
    start = [
        (LIB, "100644", b"fn a() {}\n"),
        ("scripts/lint.sh", "100755", b"true\n"),
        (SETUP_FILE, "100644", SETUP),
    ]
    commits = [{"parents": [], "time": 1700000000, "message": b"chore(core): start\n", "files": start}]
    for n, mode in enumerate(MODES):
        base = [*start, (".mintswarm/config.yaml", "100644", config(mode).encode("utf-8"))]
        commits.append(
            {"parents": [0], "time": 1700000100 + 200 * n, "message": f"chore: {mode} base\n".encode(), "files": base}
        )
        head = [
            (".mintswarm/config.yaml", "100644", config(mode).encode("utf-8")),
            (LIB, "100644", b"// a comment\nfn a() {}\nfn b() {}\n"),
            (NEW, "100644", b"fn c() {}\n"),
            ("scripts/lint.sh", "100755", b"true\n"),
            (SETUP_FILE, "100644", SETUP),
        ]
        commits.append(
            {
                "parents": [len(commits) - 1],
                "time": 1700000200 + 200 * n,
                "message": f"feat(core): {mode} head\n".encode(),
                "files": head,
            }
        )
    return {"branch": "master", "commits": commits}


RECIPE = recipe()


def base_of(mode: str) -> int:
    return 1 + 2 * MODES.index(mode)


def head_of(mode: str) -> int:
    return 2 + 2 * MODES.index(mode)


def plan_text(files: list, new_files: list) -> str:
    footprint = {
        "files": files,
        "new_files": new_files,
        "estimated_lines": 100,
        "production_lines": 80,
        "new_dependencies": [],
        "external_steps": [],
        "gate_changes": [],
        "overridden_assumptions": [],
    }
    return (
        '---\nstatus: complete\nartefact: plan\nquestions: []\nreason: ""\n'
        f"footprint: {json.dumps(footprint)}\n"
        "size: {value: M, reasons: [One change.]}\nglossary: {terms: [], remove: []}\n---\n"
        "# Plan\n\n## Steps\n1. Change it.\n"
    )


CLEAN_PLAN = plan_text([LIB, NEW], [NEW])
STEERS = [
    {
        "kind": "pr-comment",
        "author": "zmij",
        "time": "2026-12-01T00:00:00Z",
        "edited_at": None,
        "url": "https://example.com/pull/1#issuecomment-1",
        "via": "account",
    }
]


def facts_text(base: str, head: str, plan: str, steers: list) -> str:
    plan_sha = hashlib.sha256(plan.encode("utf-8")).hexdigest()
    facts = {
        "tool": "mintswarm-landing-facts",
        "version": 3,
        "pr": 1,
        "issue": 2,
        "head": head,
        "base": base,
        "fetched_at": "2026-12-01T00:00:00Z",
        "checks": [{"name": "rust-test", "conclusion": "success", "source": "check-run", "app": "github-actions"}],
        "gate_rounds": [],
        "review_rounds": [{"round": 1, "commit": head, "current": True, "verdict": "pass"}],
        "steers": steers,
        "review_requests": [],
        "approval": {
            "approver": "zmij",
            "approved_at": "2026-12-01T00:00:00Z",
            "approval_ref": None,
            "decision": {
                "path": "decision.json",
                "sha256": "e" * 64,
                "record": {
                    "tool": "mintswarm-approval-decision",
                    "approval": "plan",
                    "decision": "human",
                    "subject": {"plan": {"sha256": plan_sha}},
                },
            },
        },
    }
    return json.dumps(facts, indent=2) + "\n"


def landing_text(confidence: int, band: str, triggers: list) -> str:
    doubts = []
    if band == "likely-safe":
        doubts = [{"statement": "the stub is right", "consequence": "a wrong merge", "resolution": "read it"}]
    envelope = {
        "confidence": confidence,
        "band": band,
        "hard_triggers": triggers,
        "reason": "the change does what the plan says",
        "doubts": doubts,
    }
    return (
        '---\nstatus: complete\nartefact: landing\nquestions: []\nreason: ""\n'
        f"envelope: {json.dumps(envelope)}\n---\n# Landing: x\n\nThe judgement.\n"
    )


SAFE = landing_text(97, "safe", [])

# Each case: name, mode, its options as a dict of
#   steers (the facts' unanswered steers, none by default), landing (text or None), model (or None), floor (bool), facts_head (the mode whose head
#   the facts the decision reads name, after the floor ran on the case's own), landing_flag (whether
#   --landing is given even when the text is None).
CASES = [
    ("judged auto", "judged", {"landing": SAFE, "model": "sonnet"}),
    ("judged below the threshold", "judged", {"landing": landing_text(85, "likely-safe", [])}),
    ("judged hard trigger", "judged", {"landing": landing_text(0, "blocked", ["criterion-not-met"])}),
    ("judged authority trigger", "judged", {"landing": landing_text(96, "safe", ["credentials"])}),
    ("judged floor hit", "judged", {"landing": SAFE, "steers": STEERS}),
    ("judged missing verdict", "judged", {"landing": SAFE, "floor": False}),
    ("judged facts for another head", "judged", {"landing": SAFE, "facts_head": "shadow"}),
    ("judged unusable landing document", "judged", {"landing": "# Landing\n\nno frontmatter\n"}),
    ("judged missing landing document", "judged", {"landing": None, "landing_flag": True}),
    ("judged differing model", "judged", {"landing": SAFE, "model": "opus"}),
    ("shadow", "shadow", {"landing": SAFE, "model": "sonnet"}),
    ("dangerously-auto clean", "dangerously-auto", {"landing": None}),
    ("dangerously-auto floor hit", "dangerously-auto", {"landing": None, "steers": STEERS}),
    ("human refused", "human", {"landing": SAFE, "floor": False}),
    ("shadow without --landing", "shadow", {"landing": None}),
    ("dangerously-auto with --landing", "dangerously-auto", {"landing": SAFE}),
    ("dangerously-auto with a lone --landing-model", "dangerously-auto", {"landing": None, "model": "sonnet"}),
]


def blob(data: bytes) -> dict:
    try:
        return {"utf8": data.decode("utf-8")}
    except UnicodeDecodeError:
        return {"hex": data.hex()}


def environment(tmp: Path) -> dict:
    env = {"PATH": os.environ.get("PATH", ""), "HOME": str(tmp / "home"), "TMPDIR": str(tmp / "tmp"), "LC_ALL": "C"}
    env.update({"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull, "PYTHONDONTWRITEBYTECODE": "1"})
    if os.environ.get("MSW_RUST_BIN"):
        env["MSW_RUST_BIN"] = str(Path(os.environ["MSW_RUST_BIN"]).resolve())
    return env


def git(env: dict, *args: str, data: bytes = b"", extra: dict | None = None) -> str:
    proc = subprocess.run(["git", *args], input=data, env={**env, **(extra or {})}, capture_output=True)
    if proc.returncode != 0:
        raise RuntimeError(f"git {args[0]} failed: {proc.stderr.decode('utf-8', errors='replace').strip()}")
    return proc.stdout.decode("ascii").strip()


def build(tmp: Path, work: Path) -> list:
    """Build RECIPE into the repository at work; the commit ids, in order."""
    env = {**environment(tmp), "GIT_DIR": str(work / ".git")}
    ids = []
    for n, commit in enumerate(RECIPE["commits"]):
        index = {"GIT_INDEX_FILE": str(tmp / f"index-{n}")}
        for path, mode, data in commit["files"]:
            oid = git(env, "hash-object", "-w", "--stdin", data=data)
            git(env, "update-index", "--add", "--cacheinfo", f"{mode},{oid},{path}", extra=index)
        tree = git(env, "write-tree", extra=index)
        args = ["commit-tree", tree]
        for parent in commit["parents"]:
            args += ["-p", ids[parent]]
        date = f"{commit['time']} +0000"
        dates = {"GIT_AUTHOR_DATE": date, "GIT_COMMITTER_DATE": date, **IDENTITY}
        ids.append(git(env, *args, data=commit["message"], extra=dates))
        git(env, "update-ref", f"refs/heads/c{n}", ids[-1])
    git(env, "update-ref", f"refs/heads/{RECIPE['branch']}", ids[0])
    return ids


def run_case(tmp: Path, work: Path, ids: list, case: tuple) -> dict:
    name, mode, options = case
    steers = options.get("steers", [])
    landing = options.get("landing")
    model = options.get("model")
    base, head = ids[base_of(mode)], ids[head_of(mode)]
    for directory in ("cases", ".mintswarm"):
        shutil.rmtree(work / directory, ignore_errors=True)
    files = {PLAN: CLEAN_PLAN, FACTS: facts_text(base, head, CLEAN_PLAN, steers)}
    if landing is not None:
        files[DOCUMENT] = landing
    for path, text in files.items():
        (work / path).parent.mkdir(parents=True, exist_ok=True)
        (work / path).write_bytes(text.encode("utf-8"))
    common = ["--components", "core", "--plan", PLAN, "--base", base, "--head", head, "--facts", FACTS]
    if options.get("floor", True):
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(FLOOR), *common], cwd=work, env=environment(tmp), capture_output=True
        )
        if proc.returncode not in (0, 1):
            raise RuntimeError(f"{name}: floor.py exited {proc.returncode}: {proc.stderr.decode()}")
    if "facts_head" in options:
        # the floor ran on the case's own facts; the decision gets facts for another head
        (work / FACTS).write_bytes(
            facts_text(base, ids[head_of(options["facts_head"])], CLEAN_PLAN, steers).encode("utf-8")
        )
    argv = ["--pr", "1", *common]
    if landing is not None or options.get("landing_flag"):
        argv += ["--landing", DOCUMENT]
    if model is not None:
        argv += ["--landing-model", model]
    written = []
    for directory in ("cases", ".mintswarm/job"):
        for path in sorted((work / directory).rglob("*")):
            if path.is_file():
                written.append({"path": str(path.relative_to(work)), "bytes": blob(path.read_bytes())})
    proc = subprocess.run(
        [sys.executable, "-I", "-B", str(DECISION), *argv], cwd=work, env=environment(tmp), capture_output=True
    )
    record = work / ".mintswarm" / "job" / "outputs" / "landing.json"
    return {
        "kind": "case",
        "name": name,
        "argv": argv,
        "files": written,
        "exit": proc.returncode,
        "stdout": proc.stdout.decode("utf-8"),
        "stderr": proc.stderr.decode("utf-8"),
        "record": record.read_text(encoding="utf-8") if record.exists() else None,
    }


def main(argv: list) -> int:
    if len(argv) != 2:
        print("usage: landing_decision_capture.py OUT", file=sys.stderr)
        return 2
    with tempfile.TemporaryDirectory(prefix="msw-landing-decision-capture-") as name:
        tmp = Path(name)
        (tmp / "home").mkdir()
        (tmp / "tmp").mkdir()
        work = tmp / "work"
        git(environment(tmp), "init", "--quiet", "--template=", "-b", RECIPE["branch"], str(work))
        ids = build(tmp, work)
        commits = [
            {
                "parents": commit["parents"],
                "time": commit["time"],
                "message": blob(commit["message"]),
                "files": [{"path": path, "mode": mode, "bytes": blob(data)} for path, mode, data in commit["files"]],
                "id": oid,
            }
            for commit, oid in zip(RECIPE["commits"], ids)
        ]
        lines = [{"kind": "recipe", "branch": RECIPE["branch"], "commits": commits}]
        lines += [run_case(tmp, work, ids, case) for case in CASES]
    text = "".join(json.dumps(line, ensure_ascii=False) + "\n" for line in lines)
    Path(argv[1]).write_bytes(text.encode("utf-8"))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
