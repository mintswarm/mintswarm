#!/usr/bin/env python3
"""Offline self-test of decision.py, the landing decision.

    decision-selftest.py

Needs `git` and `yq` on PATH; nothing else, and no network. It works in a
temporary directory with its own HOME and TMPDIR, no system or global git
config and a fixed identity, and runs `git init` on a throwaway repository
with no remote. Its base commits hold the checkout's .mintswarm/config.yaml,
read with `yq -o=json` and committed as JSON text at the same path, with
`pipeline.landing.mode` set to `human`, `shadow`, `judged` and
`dangerously-auto`, and to the old `always` and `never`, one
`judged` variant with `min_confidence: 90`, one with a
`pipeline.review.agent` override whose `effort` is not a string and one in
the shape before the stage blocks; each base
has a head commit on top. Landing floor verdicts, facts files and landing
documents are written here as fixtures, bound to those commits, and
decision.py runs as `sys.executable -I decision.py ...` with the repository
as its working directory.

Checks:

- the matrix: `shadow` and `judged` against a floor that is clean, hit
  or missing (floor exit 2) and a landing document at the threshold, below
  it, `blocked` with a hard trigger, `safe` 100 with the authority trigger
  `weakens-safeguard`, unusable (a `Risk:` line) and missing:
  `would_be` is judgement.py's judged_decision for the same inputs,
  `effective` follows the mode, the exit code is 0 exactly for an
  `auto` effective decision, `acts` is false, and a comment is printed;
  under `shadow`, the record's mode reason and the comment state that the
  decision changes nothing; `dangerously-auto`, run without --landing,
  against each floor: `would_be` and `effective` are `auto` exactly on a
  clean floor, with a `not-run` judgement layer, the reason `judgement:
  not run`, a comment stating the mode and that no landing stage ran, and
  `judgement not run` on stderr;
- modes: under `human` the decision exits 2 with no record and its
  reason, with or without --landing; under `dangerously-auto`, --landing
  or --landing-model exits 2 with no record; under `shadow`, a missing
  --landing exits 2; the old `always` and `never` are an invalid config
  whose message names the replacement;
- reasons: every hit rule with its reasons, the band, confidence and
  decisive reason, each unusable hard trigger as `hard trigger` and the
  authority triggers as `requires the maintainer`, a confidence below
  min_confidence and an unusable layer's problems;
- an authority trigger: under `judged` with a clean floor, a `safe` 100
  landing document listing `weakens-safeguard` gives `human` for `would_be`
  and `effective`, the reasons say it requires the maintainer and list no
  `hard trigger`, and the comment's Confidence row says it requires the
  maintainer while the Hard triggers row is `none`;
- threshold edges: with `min_confidence: 90`, 90 is `auto` and 89 `human`,
  under `judged`;
- bindings: a verdict whose plan, facts, base, head or merge base,
  components (another list, the same reordered, or a string) or mode is
  not the run's, whose keys are out of order, whose verdict
  disagrees with its rules, whose not_evaluated does not follow its
  footprint, whose evidence is not a list, holds a non-string or is not
  empty after a footprint hit, of version 1 or 3, or that is not strict JSON;
  facts of another head, base or PR, or with another tool or version; and a
  landing document that is not UTF-8: each makes its layer unusable with a
  fixed problem and gives `human`, also under `judged` and
  `dangerously-auto`;
- a footprint hit with the diff rules not evaluated is a usable hit, listed
  in the comment;
- evidence: a clean verdict with a line-limit overrun under `evidence` is a
  usable clean floor layer carrying it, the reasons and the comment show
  it, and `would_be` follows the judgement as for any clean floor;
- approval: a human approver with no kickoff record and one with a kickoff
  decision, floor and assessment give the same `would_be`; the approver,
  the approval time and the kickoff records are in `inputs.approval`;
- the record: its keys and its layers' keys in order, the subject's PR,
  issue, commits, plan sha256 and config commit, the sha256 of the verdict,
  the facts and the landing document, and the harness, model and effort of
  implement, review and landing, from the real config and from the
  override (null for a non-string effort), each with its configured model
  and both flags false; the landing stage's model differs from
  implement's and review's; version 5;
- the landing model: with --landing-model set to a model other than the
  configured landing one, the landing entry holds that model, the
  configured one and both flags true, and implement and review are
  unchanged; with the configured model, `model_given` is true and
  `model_differs` false; without the option, both are false;
- the comment: its heading, the PR and commits, the would-be and effective
  decisions, one row per floor hit, the Confidence row with the band's
  name, score and decisive reason, the plan approval as an input the
  landing floor uses for coverage, and the agents, from the real config; a
  differing landing model shows the configured one after it, and the
  configured model shows today's row;
  hostile text with backticks, newlines, an at-sign and the steer marker
  in the reason, a doubt, a floor reason, the approver and the landing
  model stays in code spans, and no line is the steer marker; a 700-character
  doubt shows its first 600 characters marked `… (truncated)`, on one line;
- spans: decision.py's span keeps text under and exactly at the 600-character
  limit unchanged, and cuts text over it to 600 characters marked
  `… (truncated)` inside one code span, hostile text on one line;
- unusable input: bad arguments (among them a repeated, an empty and an
  argument-name --landing-model), an unknown component, an empty, a
  repeated and an unknown second name in --components, an unreadable plan,
  an unresolvable head, a base without a config, an invalid config and a
  config in the shape before the stage blocks, whose message names the
  missing pipeline.plan.approval, exit 2 with no record, even a stale one;
  every normal run replaces a stale record;
- shape: the record's top-level keys are plan-approval/decision.py's, with
  `judged_decision` and `decision` named `would_be` and `effective`, and
  `acts`, `inputs` and `agents` added;
- the checkout: `pipeline.landing.mode` is `shadow`, and pipeline.gates.run runs this
  self-test as `landing-decision-selftest`, after
  `landing-judgement-selftest`, with the runner built first and its path in
  MSW_RUST_BIN;
- hygiene: no object store is left in TMPDIR, no __pycache__ next to the
  scripts, and decision.py and this file import only the standard library.

Prints one `ok` or `FAIL` line per check, then a count, and exits 0 only
when all passed.
"""

import ast
import copy
import hashlib
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True  # leave no __pycache__ in the source tree
# decision.py reads frontmatter through $MSW_RUST_BIN, which the cases run from other directories.
if os.environ.get("MSW_RUST_BIN"):
    os.environ["MSW_RUST_BIN"] = os.path.abspath(os.environ["MSW_RUST_BIN"])

HERE = Path(__file__).resolve().parent
DECISION = HERE / "decision.py"
JUDGEMENT = HERE / "judgement.py"
LANDING_FLOOR = HERE / "floor.py"
PLAN_DECISION = HERE.parent / "plan-approval" / "decision.py"
ROOT = HERE.parents[2]
CONFIG = ROOT / ".mintswarm" / "config.yaml"
CONFIG_PATH = ".mintswarm/config.yaml"
RECORD = Path(".mintswarm/job/outputs/landing.json")
VERDICT = Path(".mintswarm/job/outputs/landing-floor.json")
STEER = "<!-- mintswarm: steer -->"
# The issue's components, in the issue's order; --components gets them comma-separated.
COMPONENTS = ["agents", "docs"]
PR = 7
ISSUE = 50
MODES = ("human", "shadow", "judged", "dangerously-auto")
# The modes the matrix runs with a landing document; dangerously-auto runs without one.
JUDGED_MODES = ("shadow", "judged")
RECORD_KEYS = [
    "tool",
    "version",
    "approval",
    "subject",
    "mode",
    "min_confidence",
    "layers",
    "would_be",
    "effective",
    "reasons",
    "acts",
    "inputs",
    "agents",
]
SUBJECT_KEYS = ["pr", "issue", "components", "plan", "base", "head", "config"]
FLOOR_LAYER_KEYS = ["status", "problems", "path", "sha256", "verdict", "rules", "not_evaluated", "evidence"]
JUDGEMENT_LAYER_KEYS = [
    "status",
    "problems",
    "stage",
    "path",
    "sha256",
    "confidence",
    "band",
    "hard_triggers",
    "doubts",
    "reasons",
]
DOUBT = {"statement": "a helper may be unused", "consequence": "dead code lands", "resolution": "grep for callers"}


class SelfTest:
    def __init__(self):
        self.failed = 0
        self.passed = 0

    def check(self, name: str, condition: bool, detail: str = "") -> bool:
        if condition:
            self.passed += 1
            print(f"ok   {name}")
        else:
            self.failed += 1
            print(f"FAIL {name}" + (f": {detail}" if detail else ""))
        return condition


T = SelfTest()


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


J = load_module("msw_landing_judgement_for_decision_selftest", JUDGEMENT)
F = load_module("msw_landing_floor_for_decision_selftest", LANDING_FLOOR)


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def text(n: int, tag: str) -> bytes:
    return "".join(f"{tag} {i}\n" for i in range(n)).encode("utf-8")


BASE_TREE = {"README.md": text(2, "readme"), "docs/guide.md": text(4, "guide")}


# --- sandbox --------------------------------------------------------------


class Sandbox:
    def __init__(self, tmp: Path):
        self.tmp = tmp
        self.repo = tmp / "repo"
        self.cases = self.repo / "cases"
        home = tmp / "home"
        home.mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(
            {
                "HOME": str(home),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_AUTHOR_NAME": "landing decision selftest",
                "GIT_AUTHOR_EMAIL": "selftest@example.invalid",
                "GIT_COMMITTER_NAME": "landing decision selftest",
                "GIT_COMMITTER_EMAIL": "selftest@example.invalid",
                "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
                "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
            }
        )
        self.store_tmp = tmp / "tmpdir"  # TMPDIR of every run: the object stores go here
        self.store_tmp.mkdir()
        env["TMPDIR"] = str(self.store_tmp)
        self.env = env
        self.repo.mkdir()
        self.cases.mkdir()
        self.git("init", "-q", "-b", "master")
        self.counter = 0
        self.trees = {}

    def git(self, *args: str, data: bytes = None, env: dict = None) -> str:
        proc = subprocess.run(["git", *args], cwd=self.repo, env=env or self.env, input=data, capture_output=True)
        if proc.returncode != 0:
            raise RuntimeError(f"git {' '.join(args)} failed: {proc.stderr.decode(errors='replace').strip()}")
        return proc.stdout.decode("utf-8").strip()

    def commit(self, files: dict, parents: tuple = (), message: str = "case") -> str:
        self.counter += 1
        records = b""
        for path, data in files.items():
            sha = self.git("hash-object", "-w", "--stdin", data=data)
            records += f"100644 {sha}\t".encode("utf-8") + path.encode("utf-8") + b"\0"
        env = dict(self.env, GIT_INDEX_FILE=str(self.tmp / f"index-{self.counter}"))
        self.git("update-index", "-z", "--index-info", data=records, env=env)
        tree = self.git("write-tree", env=env)
        os.unlink(self.tmp / f"index-{self.counter}")
        argv = ["commit-tree", tree]
        for parent in parents:
            argv += ["-p", parent]
        commit = self.git(*argv, "-m", f"{message} ({self.counter})")
        self.trees[commit] = dict(files)
        return commit

    def write(self, name: str, data: bytes) -> str:
        self.counter += 1
        slug = re.sub(r"[^A-Za-z0-9.-]+", "-", name)[:40]
        rel = f"cases/{self.counter:03d}-{slug}"
        (self.repo / rel).write_bytes(data)
        return rel

    def run(self, args: list):
        """Run decision.py over a stale record; (process, record or None)."""
        stale = self.repo / RECORD
        stale.parent.mkdir(parents=True, exist_ok=True)
        stale.write_text('{"stale": true}\n', encoding="utf-8")
        proc = subprocess.run(
            [sys.executable, "-I", str(DECISION), *args],
            cwd=self.repo,
            env=self.env,
            capture_output=True,
            text=True,
        )
        record = None
        if stale.exists():
            try:
                record = json.loads(stale.read_text(encoding="utf-8"))
            except ValueError:
                record = "unparsable"
        return proc, record


def yq_json(path: Path) -> dict:
    proc = subprocess.run(["yq", "-o=json", ".", str(path)], capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(f"yq failed on {path}: {proc.stderr.strip()}")
    return json.loads(proc.stdout)


def as_json(config: dict) -> bytes:
    return (json.dumps(config, indent=2) + "\n").encode("utf-8")


# --- fixtures -------------------------------------------------------------


def envelope(band: str, confidence: int, triggers=None, doubts=None, reason="the change does what the plan says"):
    if triggers is None:
        triggers = ["criterion-not-met"] if band == "blocked" else []
    if doubts is None:
        doubts = [DOUBT] if band == "likely-safe" else []
    return {"confidence": confidence, "band": band, "hard_triggers": triggers, "reason": reason, "doubts": doubts}


def document(env: dict, extra: str = "") -> bytes:
    """A landing document with env in its frontmatter, written as JSON, which is YAML."""
    return (
        f'---\nstatus: complete\nartefact: landing\nquestions: []\nreason: ""\nenvelope: {json.dumps(env)}\n---\n'
        f"# Landing: a change\n\nThe judgement.\n\n## Acceptance criteria\n## Conformance\n## Notes\nNone.\n{extra}"
    ).encode("utf-8")


JUDGEMENTS = {
    "at": document(envelope("safe", 95)),
    "below": document(envelope("likely-safe", 94)),
    "blocked": document(envelope("blocked", 0, triggers=["criterion-not-met", "credentials"])),
    "authority": document(envelope("safe", 100, triggers=["weakens-safeguard"])),
    "unusable": document(envelope("safe", 97), extra="Risk: low\n"),
    "missing": None,
}


def clean_facts(base: str, head: str, **changes) -> dict:
    facts = {
        "tool": "mintswarm-landing-facts",
        "version": 3,
        "pr": PR,
        "issue": ISSUE,
        "head": head,
        "base": base,
        "fetched_at": "2026-01-01T00:00:00Z",
        "checks": [],
        "gate_rounds": [],
        "review_rounds": [],
        "steers": [],
        "review_requests": [],
        "approval": {"approver": "maintainer", "approved_at": "2026-01-01T00:00:00Z", "approval_ref": None},
    }
    facts.update(changes)
    return facts


def facts_bytes(facts: dict) -> bytes:
    return (json.dumps(facts, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def rules_for(hits: dict, skip_diff: bool = False) -> tuple:
    rules = []
    skipped = list(F.DIFF_RULES) if skip_diff else []
    for name in F.RULES:
        if name in skipped:
            continue
        reasons = hits.get(name, [])
        rules.append({"rule": name, "result": "hit" if reasons else "clean", "reasons": reasons})
    return rules, skipped


def verdict_for(ctx: dict, hits: dict = None, skip_diff: bool = False, **changes) -> dict:
    rules, skipped = rules_for(hits or {}, skip_diff)
    verdict = {
        "tool": "mintswarm-landing-floor",
        "version": 4,
        "plan": {"path": ctx["plan"], "sha256": ctx["plan_sha"]},
        "facts": {"path": ctx["facts"], "sha256": ctx["facts_sha"], "checks": []},
        "components": COMPONENTS,
        "base": {"ref": ctx["base"], "commit": ctx["base"]},
        "head": {"ref": ctx["head"], "commit": ctx["head"]},
        "merge_base": ctx["base"],
        "config": CONFIG_PATH,
        "mode": ctx["mode"],
        "verdict": "hit" if any(r["result"] == "hit" for r in rules) else "clean",
        "rules": rules,
        "not_evaluated": skipped,
        "evidence": [],
    }
    verdict.update(changes)
    return verdict


OVERRUN = "the diff counts 11 lines, over the limit of 10 (estimated_lines 7 × lines_factor 1.5)"
HIT = {"steers": ["pr-comment by someone at 2026-01-02T00:00:00Z is a steer: https://example.invalid/1"]}


class Runner:
    def __init__(self, sb: Sandbox, bases: dict):
        self.sb = sb
        self.bases = bases  # name -> (base, head, mode, min_confidence)
        self.plan = sb.write("plan.md", b"# Plan: a case\n\nGenerated by decision-selftest.py.\n")
        self.plan_sha = sha256((sb.repo / self.plan).read_bytes())

    def context(self, name: str, facts=None) -> dict:
        base, head, mode, min_confidence = self.bases[name]
        if facts is None:
            facts = facts_bytes(clean_facts(base, head))
        elif isinstance(facts, dict):
            facts = facts_bytes(facts)
        path = self.sb.write("facts.json", facts)
        return {
            "name": name,
            "base": base,
            "head": head,
            "mode": mode,
            "min_confidence": min_confidence,
            "plan": self.plan,
            "plan_sha": self.plan_sha,
            "facts": path,
            "facts_sha": sha256(facts),
        }

    def run(self, ctx: dict, verdict, landing, argv: list = None, extra: list = ()):
        """verdict: a dict, raw bytes or None (missing); landing: bytes or None (missing). Under dangerously-auto,
        which runs no landing stage, no --landing is given."""
        target = self.sb.repo / VERDICT
        target.parent.mkdir(parents=True, exist_ok=True)
        target.unlink(missing_ok=True)
        verdict_bytes = None
        if verdict is not None:
            verdict_bytes = verdict if isinstance(verdict, bytes) else facts_bytes(verdict)
            target.write_bytes(verdict_bytes)
        landing_path = self.sb.write("landing.md", landing) if landing is not None else "cases/no-landing.md"
        args = argv or [
            "--pr",
            str(PR),
            "--components",
            ",".join(COMPONENTS),
            "--plan",
            ctx["plan"],
            "--base",
            ctx["base"],
            "--head",
            ctx["head"],
            "--facts",
            ctx["facts"],
        ]
        if argv is None and ctx["mode"] != "dangerously-auto":
            args += ["--landing", landing_path]
        proc, record = self.sb.run([*args, *extra])
        return proc, record, verdict_bytes, landing_path


def judged_layer(landing) -> dict:
    if landing is None:
        return {"status": "unusable", "hard_triggers": [], "confidence": None}
    return J.judgement(landing)


def expected_effective(mode: str, would_be: str, floor_verdict) -> str:
    if mode == "judged":
        return would_be
    if mode == "dangerously-auto":
        return "auto" if floor_verdict == "clean" else "human"
    return "human"


def usable_record(record) -> bool:
    return isinstance(record, dict) and list(record) == RECORD_KEYS


# --- checks ---------------------------------------------------------------


def expected_agents(real: dict) -> dict:
    """The harness, model and effort of implement, review and landing: pipeline.<stage>.agent over
    pipeline.agent."""
    pipeline = real["pipeline"]
    default = pipeline["agent"]
    own = {stage: (pipeline.get(stage) or {}).get("agent", {}) for stage in ("implement", "review", "landing")}
    return {
        stage: agent(**{k: own[stage].get(k, default[k]) for k in ("harness", "model", "effort")})
        for stage in ("implement", "review", "landing")
    }


def agent(harness, model, effort, ran=None) -> dict:
    """An agents entry: the configured model, and the one that ran when the caller stated it."""
    return {
        "harness": harness,
        "model": model if ran is None else ran,
        "effort": effort,
        "configured_model": model,
        "model_given": ran is not None,
        "model_differs": ran is not None and ran != model,
    }


def other_model(real: dict) -> str:
    """A model that is not the configured landing model, from the config itself."""
    agents = expected_agents(real)
    models = [a["model"] for a in agents.values()] + ["opus", "sonnet"]
    return next(m for m in models if m != agents["landing"]["model"])


def agents_row(agents: dict) -> str:
    def model(a):
        text = f"`{a['model']}`"
        return text + (f" (configured `{a['configured_model']}`)" if a["model_differs"] else "")

    return "- **Agents (harness, model, effort):** " + "; ".join(
        f"{stage} `{a['harness']}` {model(a)} `{a['effort']}`" for stage, a in agents.items()
    )


def check_matrix(r: Runner) -> None:
    for mode in JUDGED_MODES:
        for floor_name in ("clean", "hit", "missing"):
            for judgement_name, landing in JUDGEMENTS.items():
                name = f"matrix {mode}, floor {floor_name}, judgement {judgement_name}"
                ctx = r.context(mode)
                verdict = None if floor_name == "missing" else verdict_for(ctx, HIT if floor_name == "hit" else {})
                proc, record, _, _ = r.run(ctx, verdict, landing)
                if not T.check(f"{name}: a record", usable_record(record), proc.stderr.strip()):
                    continue
                floor_verdict = None if verdict is None else verdict["verdict"]
                would_be = J.judged_decision(floor_verdict, judged_layer(landing), ctx["min_confidence"])
                want_auto = floor_name == "clean" and judgement_name == "at"
                effective = expected_effective(mode, would_be, floor_verdict)
                problems = []
                if (would_be == "auto") != want_auto:
                    problems.append(f"judged_decision gives {would_be}")
                if record["would_be"] != would_be:
                    problems.append(f"would_be {record['would_be']}, not {would_be}")
                if record["effective"] != effective:
                    problems.append(f"effective {record['effective']}, not {effective}")
                if proc.returncode != (0 if effective == "auto" else 1):
                    problems.append(f"exit {proc.returncode}")
                if record["acts"] is not False:
                    problems.append("acts is not false")
                if record["layers"]["floor"]["status"] != ("unusable" if floor_name == "missing" else "usable"):
                    problems.append(f"floor layer {record['layers']['floor']['status']}")
                if not proc.stdout:
                    problems.append("no comment")
                if mode == "shadow":
                    if "changes nothing" not in record["reasons"][0] or "changes nothing" not in proc.stdout:
                        problems.append("shadow does not state that it changes nothing")
                    if not proc.stdout.startswith("### Shadow record: landing\n"):
                        problems.append("shadow heading")
                elif not proc.stdout.startswith("### Landing decision\n"):
                    problems.append("heading")
                T.check(name, not problems, "; ".join(problems))
    for floor_name in ("clean", "hit", "missing"):
        name = f"matrix dangerously-auto, floor {floor_name}"
        ctx = r.context("dangerously-auto")
        verdict = None if floor_name == "missing" else verdict_for(ctx, HIT if floor_name == "hit" else {})
        proc, record, _, _ = r.run(ctx, verdict, None)
        if not T.check(f"{name}: a record", usable_record(record), proc.stderr.strip()):
            continue
        want = "auto" if floor_name == "clean" else "human"
        judged = record["layers"]["judgement"]
        lines = proc.stdout.splitlines()
        problems = []
        if (record["version"], record["mode"]) != (5, "dangerously-auto"):
            problems.append(f"version {record['version']}, mode {record['mode']}")
        if (record["would_be"], record["effective"]) != (want, want):
            problems.append(f"would_be {record['would_be']}, effective {record['effective']}, not {want}")
        if proc.returncode != (0 if want == "auto" else 1):
            problems.append(f"exit {proc.returncode}")
        if judged != {
            "status": "not-run",
            "problems": [],
            "stage": "landing",
            "path": "",
            "sha256": None,
            "confidence": None,
            "band": None,
            "hard_triggers": [],
            "doubts": [],
            "reasons": [],
        }:
            problems.append(f"judgement layer {judged}")
        if "judgement: not run" not in record["reasons"] or not record["reasons"][0].startswith(
            "mode dangerously-auto:"
        ):
            problems.append(f"reasons {record['reasons']}")
        if not (
            lines
            and lines[0] == "### Landing decision"
            and any(line.startswith("Mode `dangerously-auto`.") for line in lines)
            and "- **Judgement:** not run: mode `dangerously-auto` runs no landing stage and decides on the floor."
            in lines
            and not any(line.startswith("- **Confidence:**") for line in lines)
        ):
            problems.append("the comment does not state the mode and that no landing stage ran")
        if "judgement not run" not in proc.stderr:
            problems.append(f"stderr {proc.stderr!r}")
        T.check(name, not problems, "; ".join(problems))


def check_modes(r: Runner) -> None:
    """human runs no decision; dangerously-auto refuses the landing stage's arguments; shadow needs --landing."""
    cases = [
        ("human without --landing", "human", [], "mode human: the landing decision does not run"),
        ("human with --landing", "human", ["--landing", "L"], "mode human: the landing decision does not run"),
        ("dangerously-auto with --landing", "dangerously-auto", ["--landing", "L"], "runs no landing stage"),
        (
            "dangerously-auto with --landing-model",
            "dangerously-auto",
            ["--landing-model", "opus"],
            "runs no landing stage",
        ),
        ("shadow without --landing", "shadow", [], "missing --landing"),
    ]
    landing = r.sb.write("landing.md", JUDGEMENTS["at"])
    for name, mode, extra, reason in cases:
        ctx = r.context(mode)
        extra = [landing if word == "L" else word for word in extra]
        argv = [
            "--pr",
            str(PR),
            "--components",
            ",".join(COMPONENTS),
            "--plan",
            ctx["plan"],
            "--base",
            ctx["base"],
            "--head",
            ctx["head"],
            "--facts",
            ctx["facts"],
            *extra,
        ]
        proc, record = r.sb.run(argv)
        stderr = proc.stderr.strip().splitlines()
        T.check(
            f"modes: {name} exits 2 with no record and the reason",
            proc.returncode == 2 and record is None and proc.stdout == "" and len(stderr) == 1 and reason in stderr[0],
            f"exit {proc.returncode}, record {record!r}, stderr {stderr}",
        )
    for old, new in (("always", "human"), ("never", "dangerously-auto")):
        ctx = r.context(f"mode-{old}")
        proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["at"])
        stderr = proc.stderr.strip()
        T.check(
            f"modes: the old {old} is an invalid config naming {new}",
            proc.returncode == 2 and record is None and stderr.endswith(f"; {old} is now {new}"),
            stderr,
        )


def check_reasons(r: Runner) -> None:
    ctx = r.context("judged")
    hits = {"steers": HIT["steers"], "review": ["there is no review round", "another reason"]}
    proc, record, _, _ = r.run(ctx, verdict_for(ctx, hits), JUDGEMENTS["blocked"])
    reasons = record["reasons"] if usable_record(record) else []
    want = [
        "floor: hit on review, steers",
        "floor hit review: there is no review round; another reason",
        "floor hit steers: " + HIT["steers"][0],
        "judgement: blocked 0: the change does what the plan says",
        "judgement: hard trigger criterion-not-met",
        "judgement: requires the maintainer: credentials",
        "would_be: human",
        "effective: human",
    ]
    T.check("reasons: hit rules and hard triggers", all(w in reasons for w in want), json.dumps(reasons))
    proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["below"])
    reasons = record["reasons"] if usable_record(record) else []
    T.check(
        "reasons: clean floor and a confidence below min_confidence",
        f"floor: clean, {len(F.RULES)} of {len(F.RULES)} rules" in reasons
        and "judgement: confidence 94 below min_confidence 95" in reasons
        and reasons[0].startswith("mode judged:"),
        json.dumps(reasons),
    )
    proc, record, _, _ = r.run(ctx, None, JUDGEMENTS["unusable"])
    reasons = record["reasons"] if usable_record(record) else []
    T.check(
        "reasons: unusable layers give their problems",
        "floor: the floor verdict is missing" in reasons
        and "judgement: the landing document has a line starting with 'Risk:'" in reasons,
        json.dumps(reasons),
    )


def check_authority(r: Runner) -> None:
    ctx = r.context("judged")
    proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["authority"])
    ok = usable_record(record)
    reasons = record["reasons"] if ok else []
    lines = proc.stdout.splitlines()
    confidence = [line for line in lines if line.startswith("- **Confidence:** ")]
    T.check(
        "authority: weakens-safeguard at safe 100 with a clean floor is human",
        ok
        and record["layers"]["floor"]["verdict"] == "clean"
        and record["layers"]["judgement"]["status"] == "usable"
        and record["would_be"] == "human"
        and record["effective"] == "human"
        and proc.returncode == 1,
        proc.stderr.strip(),
    )
    T.check(
        "authority: the reasons name the trigger",
        "judgement: requires the maintainer: weakens-safeguard" in reasons
        and not any(reason.startswith("judgement: hard trigger") for reason in reasons),
        json.dumps(reasons),
    )
    T.check(
        "authority: the Confidence row requires the maintainer and the Hard triggers row is none",
        len(confidence) == 1
        and "`Safe · 100` · requires the maintainer: `weakens-safeguard` (min_confidence" in confidence[0]
        and "- **Hard triggers:** none" in lines,
        proc.stdout,
    )


def check_threshold(r: Runner) -> None:
    for confidence, want in ((90, "auto"), (89, "human")):
        band = "likely-safe" if confidence >= 80 else "needs-review"
        ctx = r.context("judged-90")
        proc, record, _, _ = r.run(ctx, verdict_for(ctx), document(envelope(band, confidence, doubts=[DOUBT])))
        ok = usable_record(record) and record["min_confidence"] == 90 and record["effective"] == want
        T.check(f"threshold: {confidence} against min_confidence 90 is {want}", ok, proc.stderr.strip())
        if confidence == 90:
            T.check("threshold: auto exits 0", proc.returncode == 0, str(proc.returncode))


def check_bindings(r: Runner) -> None:
    good = JUDGEMENTS["at"]
    other = r.bases["shadow"][0]

    def edit(change):
        return lambda ctx: change(verdict_for(ctx), ctx)

    def setting(key, value):
        def change(v, ctx):
            v[key] = value(ctx) if callable(value) else value
            return v

        return change

    cases = [
        (
            "verdict plan",
            edit(setting("plan", lambda c: {"path": c["plan"], "sha256": "0" * 64})),
            "the floor verdict's plan.sha256 does not match the plan",
        ),
        (
            "verdict facts",
            edit(setting("facts", lambda c: {"path": c["facts"], "sha256": "0" * 64, "checks": []})),
            "the floor verdict's facts.sha256 does not match the facts file",
        ),
        (
            "verdict base",
            edit(setting("base", {"ref": "x", "commit": other})),
            "the floor verdict's base.commit does not match the base",
        ),
        (
            "verdict head",
            edit(setting("head", {"ref": "x", "commit": other})),
            "the floor verdict's head.commit does not match the head",
        ),
        (
            "verdict merge base",
            edit(setting("merge_base", other)),
            "the floor verdict's merge_base does not match the merge base",
        ),
        ("verdict mode", edit(setting("mode", "human")), "the floor verdict's mode does not match the base config"),
        (
            "verdict components",
            edit(setting("components", ["agents"])),
            "the floor verdict's components do not match --components",
        ),
        (
            "verdict components reordered",
            edit(setting("components", ["docs", "agents"])),
            "the floor verdict's components do not match --components",
        ),
        (
            "verdict components a string",
            edit(setting("components", "agents,docs")),
            "the floor verdict's components do not match --components",
        ),
        (
            "verdict key order",
            lambda ctx: dict(reversed(list(verdict_for(ctx).items()))),
            "the floor verdict's keys are not landing/floor.py's, in order",
        ),
        (
            "verdict disagrees with its rules",
            lambda ctx: verdict_for(ctx, HIT, verdict="clean"),
            "the floor verdict's verdict does not agree with its rules",
        ),
        (
            "verdict skips the diff rules without a footprint hit",
            lambda ctx: verdict_for(ctx, skip_diff=True),
            "the floor verdict's not_evaluated does not follow its footprint result",
        ),
        (
            "verdict tool",
            edit(setting("tool", "mintswarm-plan-floor")),
            "the floor verdict's tool or version is not landing/floor.py's",
        ),
        (
            "verdict of version 1",
            edit(setting("version", 1)),
            "the floor verdict's tool or version is not landing/floor.py's",
        ),
        (
            "verdict of version 3",
            edit(setting("version", 3)),
            "the floor verdict's tool or version is not landing/floor.py's",
        ),
        (
            "verdict evidence not a list",
            edit(setting("evidence", "the diff counts 11 lines")),
            "the floor verdict's evidence is not a list of strings",
        ),
        (
            "verdict evidence holding a non-string",
            edit(setting("evidence", ["the diff counts 11 lines", 11])),
            "the floor verdict's evidence is not a list of strings",
        ),
        (
            "verdict evidence after a footprint hit",
            lambda ctx: verdict_for(
                ctx, {"footprint": ["the footprint is missing"]}, skip_diff=True, evidence=[OVERRUN]
            ),
            "the floor verdict's evidence is not empty after a footprint hit",
        ),
        (
            "verdict not strict JSON",
            lambda ctx: facts_bytes(verdict_for(ctx)).replace(b'"tool"', b'"tool": "x", "tool"', 1),
            "the floor verdict is not strict JSON",
        ),
    ]
    for name, make, problem in cases:
        for mode in ("judged", "dangerously-auto"):
            ctx = r.context(mode)
            proc, record, _, _ = r.run(ctx, make(ctx), good)
            ok = (
                usable_record(record)
                and record["layers"]["floor"]["status"] == "unusable"
                and problem in record["layers"]["floor"]["problems"]
                and record["would_be"] == "human"
                and record["effective"] == "human"
                and proc.returncode == 1
            )
            T.check(f"bindings: {name} under {mode}", ok, json.dumps(record)[:400] if record else proc.stderr)

    base, head = r.bases["judged"][0], r.bases["judged"][1]
    facts_cases = [
        ("facts head", clean_facts(base, other), "the facts file's head does not match --head"),
        ("facts base", clean_facts(other, head), "the facts file's base does not match --base"),
        ("facts pr", clean_facts(base, head, pr=PR + 1), "the facts file's pr does not match --pr"),
        (
            "facts tool",
            clean_facts(base, head, tool="mintswarm-landing-floor"),
            "the facts file's tool or version is not collect-facts.py's",
        ),
        (
            "facts version",
            clean_facts(base, head, version=2),
            "the facts file's tool or version is not collect-facts.py's",
        ),
        ("facts not JSON", b"{not json", "the facts file is not strict JSON"),
    ]
    for name, facts, problem in facts_cases:
        for mode in ("judged", "dangerously-auto"):
            ctx = r.context(mode, facts)
            proc, record, _, _ = r.run(ctx, verdict_for(ctx), good)
            ok = (
                usable_record(record)
                and record["layers"]["floor"]["status"] == "unusable"
                and problem in record["layers"]["floor"]["problems"]
                and record["effective"] == "human"
                and record["subject"]["issue"] is None
                and record["inputs"]["approval"]["approver"] is None
            )
            T.check(f"bindings: {name} under {mode}", ok, json.dumps(record)[:400] if record else proc.stderr)

    ctx = r.context("judged")
    proc, record, _, _ = r.run(ctx, verdict_for(ctx), b"# Landing\n\xff\xfe\n")
    ok = (
        usable_record(record)
        and record["layers"]["judgement"]["status"] == "unusable"
        and record["layers"]["judgement"]["problems"] == ["the landing document is not UTF-8"]
        and record["effective"] == "human"
    )
    T.check("bindings: a landing document that is not UTF-8", ok, proc.stderr.strip())

    ctx = r.context("dangerously-auto")
    proc, record, _, _ = r.run(ctx, verdict_for(ctx, {"footprint": ["the footprint is missing"]}, skip_diff=True), good)
    ok = (
        usable_record(record)
        and record["layers"]["floor"]["status"] == "usable"
        and record["layers"]["floor"]["not_evaluated"] == list(F.DIFF_RULES)
        and record["effective"] == "human"
        and "- **Not evaluated:** `size`" in proc.stdout.splitlines()
    )
    T.check("bindings: a footprint hit with the diff rules not evaluated is a usable hit", ok, proc.stdout)


def check_evidence(r: Runner) -> None:
    for name in ("at", "below"):
        landing = JUDGEMENTS[name]
        ctx = r.context("judged")
        proc, record, _, _ = r.run(ctx, verdict_for(ctx, evidence=[OVERRUN]), landing)
        if not T.check(f"evidence, judgement {name}: a record", usable_record(record), proc.stderr.strip()):
            continue
        floor_ = record["layers"]["floor"]
        would_be = J.judged_decision("clean", judged_layer(landing), ctx["min_confidence"])
        problems = []
        if floor_["status"] != "usable" or floor_["verdict"] != "clean" or floor_["evidence"] != [OVERRUN]:
            problems.append(f"floor layer {json.dumps(floor_)}")
        if record["would_be"] != would_be or (would_be == "auto") != (name == "at"):
            problems.append(f"would_be {record['would_be']}, not {would_be}")
        if f"floor evidence: {OVERRUN}" not in record["reasons"]:
            problems.append(f"reasons {json.dumps(record['reasons'])}")
        if f"- **Floor evidence:** `{OVERRUN}`" not in proc.stdout.splitlines():
            problems.append(f"comment {proc.stdout!r}")
        T.check(f"evidence, judgement {name}: a usable clean floor that shows it", not problems, "; ".join(problems))
    ctx = r.context("judged")
    proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["at"])
    T.check(
        "evidence: none gives no evidence reason or row",
        usable_record(record)
        and record["layers"]["floor"]["evidence"] == []
        and not any(x.startswith("floor evidence:") for x in record["reasons"])
        and "Floor evidence" not in proc.stdout,
        proc.stdout,
    )


def check_approval(r: Runner) -> None:
    base, head = r.bases["judged"][0], r.bases["judged"][1]
    human = {"approver": "zmij", "approved_at": "2026-11-20T10:00:00Z", "approval_ref": "https://example.invalid/c/1"}
    kickoff = dict(
        human,
        decision={"path": "decision.json", "sha256": "1" * 64, "record": {"tool": "mintswarm-approval-decision"}},
        kickoff_floor={"path": "floor.json", "sha256": "2" * 64, "record": {"tool": "mintswarm-plan-floor"}},
        assessment={"path": "assessment.md", "sha256": "3" * 64, "confidence": 40, "band": "uncertain"},
    )
    results = {}
    for name, approval in (("human, no kickoff record", human), ("with kickoff records", kickoff)):
        ctx = r.context("judged", clean_facts(base, head, approval=approval))
        proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["at"])
        results[name] = record
        inputs = record["inputs"]["approval"] if usable_record(record) else {}
        ok = (
            inputs.get("approver") == "zmij"
            and inputs.get("approved_at") == "2026-11-20T10:00:00Z"
            and inputs.get("approval_ref") == "https://example.invalid/c/1"
        )
        T.check(f"approval: {name}: approver and time are inputs", ok, json.dumps(inputs))
        if mode_line := [line for line in proc.stdout.splitlines() if line.startswith("- **Plan approval")]:
            T.check(
                f"approval: {name}: in the comment as an input the floor uses for coverage",
                mode_line[0]
                == (
                    "- **Plan approval (input):** "
                    "approver `zmij`, approved at `2026-11-20T10:00:00Z`"
                ),
                mode_line[0],
            )
    a, b = results["human, no kickoff record"], results["with kickoff records"]
    T.check(
        "approval: a human approval with no kickoff record leaves would_be as it is",
        usable_record(a) and usable_record(b) and a["would_be"] == b["would_be"] == "auto",
        f"{a and a.get('would_be')} {b and b.get('would_be')}",
    )
    T.check(
        "approval: kickoff records are listed, none without them",
        usable_record(a)
        and usable_record(b)
        and a["inputs"]["approval"]["kickoff_records"] == []
        and b["inputs"]["approval"]["kickoff_records"]
        == [
            {"kind": "decision", "path": "decision.json", "sha256": "1" * 64},
            {"kind": "kickoff_floor", "path": "floor.json", "sha256": "2" * 64},
            {"kind": "assessment", "path": "assessment.md", "sha256": "3" * 64},
        ],
        json.dumps(b["inputs"]["approval"] if usable_record(b) else None),
    )


def check_record(r: Runner, real: dict) -> None:
    ctx = r.context("shadow")
    proc, record, verdict_bytes, landing_path = r.run(ctx, verdict_for(ctx, HIT), JUDGEMENTS["below"])
    if not T.check("record: written with its keys in order", usable_record(record), proc.stderr.strip()):
        return
    subject = record["subject"]
    T.check("record: subject keys in order", list(subject) == SUBJECT_KEYS, json.dumps(list(subject)))
    T.check(
        "record: tool, version and approval",
        (record["tool"], record["version"], record["approval"]) == ("mintswarm-landing-decision", 5, "landing"),
    )
    T.check(
        "record: subject",
        subject
        == {
            "pr": PR,
            "issue": ISSUE,
            "components": COMPONENTS,
            "plan": {"path": ctx["plan"], "sha256": ctx["plan_sha"]},
            "base": {"ref": ctx["base"], "commit": ctx["base"]},
            "head": {"ref": ctx["head"], "commit": ctx["head"]},
            "config": {"path": CONFIG_PATH, "commit": ctx["base"]},
        },
        json.dumps(subject),
    )
    floor_ = record["layers"]["floor"]
    judged = record["layers"]["judgement"]
    T.check("record: floor layer keys in order", list(floor_) == FLOOR_LAYER_KEYS, json.dumps(list(floor_)))
    T.check("record: judgement layer keys in order", list(judged) == JUDGEMENT_LAYER_KEYS, json.dumps(list(judged)))
    T.check(
        "record: the sha256 of the verdict, the landing document and the facts",
        floor_["sha256"] == sha256(verdict_bytes)
        and floor_["path"] == str(VERDICT)
        and judged["sha256"] == sha256(JUDGEMENTS["below"])
        and judged["path"] == landing_path
        and judged["stage"] == "landing"
        and record["inputs"]["facts"] == {"path": ctx["facts"], "sha256": ctx["facts_sha"]},
        json.dumps([floor_["sha256"], judged["sha256"], record["inputs"]["facts"]]),
    )
    T.check(
        "record: the judgement layer's envelope",
        judged["confidence"] == 94
        and judged["band"] == "likely-safe"
        and judged["doubts"] == [DOUBT]
        and judged["reasons"] == ["the change does what the plan says"],
        json.dumps(judged),
    )
    default = real["pipeline"]["agent"]
    want = expected_agents(real)
    T.check("record: agents from the real config", record["agents"] == want, json.dumps(record["agents"]))
    agents = record["agents"]
    T.check(
        "record: the landing stage's model differs from implement's and review's",
        isinstance(agents["landing"]["model"], str)
        and agents["landing"]["model"] not in (agents["implement"]["model"], agents["review"]["model"]),
        json.dumps(agents),
    )
    T.check("record: mode and min_confidence", (record["mode"], record["min_confidence"]) == ("shadow", 95))

    ctx = r.context("override")
    proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["at"])
    want = dict(want, review=agent(default["harness"], "sonnet", None))
    T.check(
        "record: pipeline.review.agent over pipeline.agent, null for a non-string effort",
        usable_record(record) and record["agents"] == want,
        json.dumps(record["agents"] if usable_record(record) else None),
    )

    configured = expected_agents(real)
    landing = configured["landing"]
    other = other_model(real)
    cases = (
        ("a model other than the configured one", ["--landing-model", other], other, True, True),
        ("the configured model", ["--landing-model", landing["model"]], landing["model"], True, False),
        ("no --landing-model", [], landing["model"], False, False),
    )
    for name, extra, model, given, differs in cases:
        ctx = r.context("shadow")
        proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["at"], extra=extra)
        got = record["agents"] if usable_record(record) else None
        want = dict(
            configured,
            landing=dict(landing, model=model, model_given=given, model_differs=differs),
        )
        T.check(
            f"record: landing model with {name}",
            got == want and got["landing"]["configured_model"] == landing["model"],
            json.dumps(got) + " " + proc.stderr.strip(),
        )


def check_comment(r: Runner, real: dict) -> None:
    ctx = r.context("shadow")
    proc, record, _, _ = r.run(ctx, verdict_for(ctx, HIT), JUDGEMENTS["at"])
    lines = proc.stdout.splitlines()
    want = [
        "### Shadow record: landing",
        "Mode `shadow`. This decision changes nothing: the maintainer approves this PR and the bot merges it "
        "as before.",
        f"- **PR:** #{PR}, head commit `{ctx['head']}`, base commit `{ctx['base']}`",
        "- **Floor:** hit on `steers`",
        f"- **Floor hit `steers`:** `{HIT['steers'][0]}`",
        "- **Confidence:** `Safe · 95` (min_confidence 95), `the change does what the plan says`",
        "- **Hard triggers:** none",
        "- **Would-be decision:** `human`",
        "- **Effective decision:** `human`",
        (
            "- **Plan approval (input):** "
            "approver `maintainer`, approved at `2026-01-01T00:00:00Z`"
        ),
        "- **Agents (harness, model, effort):** "
        + "; ".join(
            f"{stage} `{a['harness']}` `{a['model']}` `{a['effort']}`" for stage, a in expected_agents(real).items()
        ),
    ]
    missing = [w for w in want if w not in lines]
    T.check("comment: rows", not missing, json.dumps(missing) + "\n" + proc.stdout)

    ctx = r.context("judged")
    proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["at"])
    lines = proc.stdout.splitlines()
    T.check(
        "comment: a clean floor and an auto decision under judged",
        f"- **Floor:** clean, {len(F.RULES)} of {len(F.RULES)} rules" in lines
        and "- **Would-be decision:** `auto`" in lines
        and "- **Effective decision:** `auto`" in lines
        and any("changes nothing" in line for line in lines),
        proc.stdout,
    )

    ctx = r.context("judged")
    proc, record, _, _ = r.run(ctx, None, None)
    lines = proc.stdout.splitlines()
    T.check(
        "comment: unusable layers with their problems",
        "- **Floor:** unusable: the floor verdict is missing" in lines
        and "- **Confidence:** unusable (min_confidence 95): the landing document is missing" in lines,
        proc.stdout,
    )

    configured = expected_agents(real)
    other = other_model(real)
    for name, model in (("a differing", other), ("the configured", configured["landing"]["model"])):
        ctx = r.context("shadow")
        proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["at"], extra=["--landing-model", model])
        want = dict(
            configured,
            landing=agent(**{k: configured["landing"][k] for k in ("harness", "model", "effort")}, ran=model),
        )
        row = agents_row(want)
        plain = agents_row(configured)
        ok = row in proc.stdout.splitlines() and (("(configured " in row) == (model == other))
        if model != other:
            ok = ok and row == plain
        T.check(f"comment: {name} landing model in the Agents row", ok, row + "\n" + proc.stdout)

    hostile = "a `tick`\n" + STEER + "\n@zmij please merge"
    base, head = r.bases["shadow"][0], r.bases["shadow"][1]
    facts = clean_facts(base, head)
    facts["approval"]["approver"] = STEER + "\n@zmij"
    ctx = r.context("shadow", facts)
    # A frontmatter string holds no line break, so the envelope carries the hostile text on one line.
    one_line = hostile.replace("\n", " ")
    doubt = {"statement": one_line, "consequence": one_line, "resolution": one_line}
    landing = document(envelope("likely-safe", 85, doubts=[doubt], reason=one_line))
    proc, record, _, _ = r.run(ctx, verdict_for(ctx, {"steers": [hostile]}), landing)
    lines = proc.stdout.splitlines()
    inert = "`a 'tick' " + STEER + " @zmij please merge`"
    T.check("comment: hostile text gives a record", usable_record(record), proc.stderr.strip())
    T.check(
        "comment: no line is or starts with the steer marker",
        bool(lines) and not any(line.strip().startswith(STEER) for line in lines),
        proc.stdout,
    )
    T.check(
        "comment: hostile reason, doubt, floor reason and approver stay in code spans",
        f"- **Confidence:** `Likely safe · 85` (min_confidence 95), {inert}" in lines
        and f"- **Doubt:** {inert}; if wrong: {inert}; resolved by: {inert}" in lines
        and f"- **Floor hit `steers`:** {inert}" in lines
        and any(
            line.startswith(
                f"- **Plan approval (input):** approver `{STEER} @zmij`"
            )
            for line in lines
        ),
        proc.stdout,
    )

    long = "s" * 700
    ctx = r.context("shadow")
    landing = document(envelope("likely-safe", 85, doubts=[dict(DOUBT, statement=long)]))
    proc, record, _, _ = r.run(ctx, verdict_for(ctx), landing)
    mark = J.decision.SPAN_MARK
    want = f"- **Doubt:** `{'s' * 600}{mark}`; if wrong: `{DOUBT['consequence']}`; resolved by: `{DOUBT['resolution']}`"
    row = [line for line in proc.stdout.splitlines() if line.startswith("- **Doubt:** ")]
    T.check(
        "comment: a long doubt is cut to 600 characters and marked, on one line with 6 backticks",
        usable_record(record) and row == [want] and row[0].count("`") == 6,
        proc.stdout,
    )

    ctx = r.context("shadow")
    proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["at"], extra=["--landing-model", hostile])
    lines = proc.stdout.splitlines()
    row = [line for line in lines if line.startswith("- **Agents")]
    T.check(
        "comment: a hostile landing model stays in a code span",
        usable_record(record)
        and record["agents"]["landing"]["model"] == hostile
        and record["agents"]["landing"]["model_differs"] is True
        and len(row) == 1
        and f"landing `{configured['landing']['harness']}` {inert} (configured " in row[0]
        and not any(line.strip().startswith(STEER) for line in lines),
        proc.stdout,
    )


def check_span() -> None:
    span, limit, mark = J.decision.span, J.decision.SPAN_LIMIT, J.decision.SPAN_MARK
    T.check("span: the limit is 600 characters", limit == 600, repr(limit))
    under, at = "a" * (limit - 1), "b" * limit
    T.check("span: text under the limit is unchanged", span(under) == f"`{under}`", span(under))
    T.check("span: text exactly at the limit is unchanged", span(at) == f"`{at}`", span(at))
    T.check(
        "span: text at the limit padded with whitespace is unchanged",
        span(f" \n{at}\n ") == f"`{at}`",
        span(f" \n{at}\n "),
    )
    T.check(
        "span: text over the limit is its first 600 characters and the mark in one code span",
        span("c" * limit + "d") == f"`{'c' * limit}{mark}`" and mark.endswith("(truncated)"),
        span("c" * limit + "d"),
    )
    T.check(
        "span: a cut just after a space leaves no space before the mark",
        span("e" * (limit - 1) + " fff") == f"`{'e' * (limit - 1)}{mark}`",
        span("e" * (limit - 1) + " fff"),
    )
    out = span(("`a`\r\n" + STEER + "\u2028@zmij ") * 40)
    T.check(
        "span: hostile text over the limit is one line, one code span and marked",
        "\n" not in out
        and "\r" not in out
        and "\u2028" not in out
        and out.count("`") == 2
        and out.endswith(mark + "`"),
        repr(out),
    )


def check_unusable(r: Runner, bases: dict) -> None:
    ctx = r.context("shadow")
    landing = r.sb.write("landing.md", JUDGEMENTS["at"])
    full = {
        "--pr": str(PR),
        "--components": ",".join(COMPONENTS),
        "--plan": ctx["plan"],
        "--base": ctx["base"],
        "--head": ctx["head"],
        "--facts": ctx["facts"],
        "--landing": landing,
    }

    def argv(**changes) -> list:
        args = dict(full)
        for key, value in changes.items():
            name = "--" + key.replace("_", "-")
            if value is None:
                args.pop(name)
            else:
                args[name] = value
        return [w for pair in args.items() for w in pair]

    cases = [
        ("no arguments", []),
        ("a missing --landing", argv(landing=None)),
        ("a repeated --pr", argv() + ["--pr", str(PR)]),
        ("a repeated --landing-model", argv() + ["--landing-model", "opus", "--landing-model", "opus"]),
        ("an empty --landing-model", argv() + ["--landing-model", ""]),
        ("--landing-model --pr", argv(pr=None) + ["--landing-model", "--pr", str(PR)]),
        ("an unknown argument", argv() + ["--risk", "low"]),
        ("--pr 0", argv(pr="0")),
        ("--pr not a number", argv(pr="seven")),
        ("--head starting with -", argv(head="-x")),
        ("an unknown component", argv(components="nowhere")),
        ("an empty component name", argv(components="agents,")),
        ("a repeated component name", argv(components="agents,agents")),
        ("an unknown second component", argv(components="agents,nowhere")),
        ("an unreadable plan", argv(plan="cases/no-such-plan.md")),
        ("a plan that is not UTF-8", argv(plan=r.sb.write("bad-plan.md", b"\xff\xfe"))),
        ("an unresolvable head", argv(head="no-such-ref")),
        ("a base without a config", argv(base=bases["noconfig"][0])),
        ("an invalid config", argv(base=bases["invalid"][0])),
        ("a config in the old shape", argv(base=bases["old-shape"][0])),
    ]
    for name, args in cases:
        proc, record = r.sb.run(args)
        stderr = proc.stderr.strip().splitlines()
        T.check(
            f"unusable: {name} exits 2 with no record",
            proc.returncode == 2 and record is None and proc.stdout == "" and len(stderr) == 1,
            f"exit {proc.returncode}, record {record!r}, stderr {stderr}",
        )
        if name == "a config in the old shape":
            T.check(
                "unusable: a config in the old shape names pipeline.plan.approval",
                any("pipeline.plan.approval is missing" in line for line in stderr),
                str(stderr),
            )


def check_stale(r: Runner) -> None:
    ctx = r.context("judged")
    proc, record, _, _ = r.run(ctx, verdict_for(ctx), JUDGEMENTS["at"])
    T.check("stale: a normal run replaces a stale record", usable_record(record), json.dumps(record)[:200])
    leftovers = [p.name for p in (r.sb.repo / RECORD).parent.iterdir() if p.name.startswith(".landing.")]
    T.check("stale: no temporary record is left", not leftovers, str(leftovers))


def plan_record_keys() -> list:
    """The top-level keys of plan-approval/decision.py's record, from its source."""
    tree = ast.parse(PLAN_DECISION.read_text(encoding="utf-8"))
    for node in ast.walk(tree):
        if (
            isinstance(node, ast.Assign)
            and any(isinstance(t, ast.Name) and t.id == "record" for t in node.targets)
            and isinstance(node.value, ast.Dict)
        ):
            return [k.value for k in node.value.keys if isinstance(k, ast.Constant)]
    return []


def check_shape() -> None:
    plan = plan_record_keys()
    renamed = [{"judged_decision": "would_be", "decision": "effective"}.get(k, k) for k in plan]
    T.check(
        "shape: the record's keys are plan decision's, renamed, then acts, inputs and agents",
        bool(plan) and RECORD_KEYS == renamed + ["acts", "inputs", "agents"],
        json.dumps(plan),
    )


def old_shape(config: dict) -> None:
    """The config as it was before the stage blocks: decision.py names the missing pipeline.plan.approval."""
    pipeline = config["pipeline"]
    stages = {name: pipeline[name].pop("agent") for name in ("assess", "gates", "landing") if "agent" in pipeline[name]}
    config["agents"] = {"default": pipeline.pop("agent"), "stages": stages}
    config["design"] = pipeline.pop("design")
    config["gates"] = pipeline.pop("gates")
    pipeline["plan_approval"] = dict(pipeline.pop("plan")["approval"], non_production=pipeline.pop("non_production"))
    pipeline["dependencies"] = {"review": pipeline["review"].pop("dependencies")}
    pipeline["review"].update(reviewers=pipeline.pop("reviewers"), clear=pipeline.pop("clear"))


def check_checkout(real: dict) -> None:
    T.check(
        "checkout: pipeline.landing.mode is shadow",
        real.get("pipeline", {}).get("landing", {}).get("mode") == "shadow",
        json.dumps(real.get("pipeline", {}).get("landing")),
    )
    run = real.get("pipeline", {}).get("gates", {}).get("run", [])
    gates = [g.get("name") for g in run]
    commands = {g.get("name"): g.get("command") for g in run}
    ok = (
        "landing-decision-selftest" in gates
        and "landing-judgement-selftest" in gates
        and gates.index("landing-decision-selftest") == gates.index("landing-judgement-selftest") + 1
        and commands["landing-decision-selftest"]
        == "make -f Makefile cargo-build -- -p mintswarm-runner && MSW_RUST_BIN=build/target/debug/mintswarm-runner "
        "python3 .mintswarm/dogfood/landing/decision-selftest.py"
    )
    T.check("checkout: pipeline.gates.run runs this self-test after landing-judgement-selftest", ok, json.dumps(gates))


def check_hygiene(sb: Sandbox) -> None:
    stores = [p.name for p in sb.store_tmp.iterdir()]
    T.check("hygiene: no object store is left in TMPDIR", not stores, str(stores))
    caches = [str(p) for p in (HERE, PLAN_DECISION.parent) if (p / "__pycache__").exists()]
    T.check("hygiene: no __pycache__ next to the scripts", not caches, str(caches))
    for path in (DECISION, Path(__file__).resolve()):
        tree = ast.parse(path.read_text(encoding="utf-8"))
        names = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                names.update(alias.name.split(".")[0] for alias in node.names)
            elif isinstance(node, ast.ImportFrom):
                names.add("." if node.level else node.module.split(".")[0])
        outside = sorted(n for n in names if n not in sys.stdlib_module_names)
        T.check(f"hygiene: {path.name} imports only the standard library", not outside, str(outside))


def build_bases(sb: Sandbox, real: dict) -> dict:
    bases = {}

    def variant(name: str, change=None, config=True) -> None:
        tree = dict(BASE_TREE)
        mode, threshold = None, None
        if config:
            cfg = copy.deepcopy(real)
            if change is not None:
                change(cfg)
            tree[CONFIG_PATH] = as_json(cfg)
            landing = cfg["pipeline"]["landing"]
            mode, threshold = landing.get("mode"), landing.get("min_confidence", 95)
        base = sb.commit(tree, (), f"base {name}")
        head = sb.commit({**tree, "docs/guide.md": text(5, "guide")}, (base,), f"head {name}")
        bases[name] = (base, head, mode, threshold)

    def landing(**values):
        return lambda c: c["pipeline"]["landing"].update(values)

    for mode in MODES:
        variant(mode, landing(mode=mode))
    for old in ("always", "never"):
        variant(f"mode-{old}", landing(mode=old))
    variant("judged-90", landing(mode="judged", min_confidence=90))
    variant(
        "override",
        lambda c: (
            c["pipeline"]["landing"].update(mode="shadow"),
            c["pipeline"]["review"].update(agent={"model": "sonnet", "effort": 3}),
        ),
    )
    variant("invalid", landing(mode="sometimes"))
    variant("old-shape", old_shape)
    variant("noconfig", config=False)
    return bases


def main() -> int:
    for tool in ("git", "yq"):
        if shutil.which(tool) is None:
            print(f"decision-selftest.py: {tool} is not on PATH", file=sys.stderr)
            return 2
    real = yq_json(CONFIG)
    with tempfile.TemporaryDirectory(prefix="msw-landing-decision-") as tmp:
        sb = Sandbox(Path(tmp))
        bases = build_bases(sb, real)
        runner = Runner(sb, bases)
        check_matrix(runner)
        check_modes(runner)
        check_reasons(runner)
        check_authority(runner)
        check_threshold(runner)
        check_bindings(runner)
        check_evidence(runner)
        check_approval(runner)
        check_record(runner, real)
        check_comment(runner, real)
        check_unusable(runner, bases)
        check_stale(runner)
        check_hygiene(sb)
    check_span()
    check_shape()
    check_checkout(real)
    print(f"{T.passed} passed, {T.failed} failed")
    return 0 if T.failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
