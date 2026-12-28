#!/usr/bin/env python3
"""Offline self-test of floor.py, the structure floor of decomposition approval.

    MSW_RUST_BIN=<mintswarm-runner> selftest.py

Needs `git` on PATH and MSW_RUST_BIN, the mintswarm-runner binary whose
`tool frontmatter show` floor.py reads the children with; nothing else, and
no network. A missing or non-executable MSW_RUST_BIN exits 2 before any check
runs. It works in a temporary directory with its own HOME, no system or
global git config and a fixed identity, and runs `git init` on a throwaway
repository with no remote. Its commits: `noconfig`, an empty commit; `base`,
a config whose components are agents, docs and web; and HEAD, a config that
adds `extra` and drops `web`, with an uncommitted worktree config that does
the same. `badcomponents` is a branch whose config has `components` as a
list. All fixtures are inline: decompositions, with their children in the
frontmatter and a `### <key>` body section per child, and parent issues are
built here and written under `cases/`. floor.py runs as
`sys.executable floor.py ...` with the repository as its working directory
and a TMPDIR inside the sandbox.

Checks:

- verdict shape, on every run that exits 0 or 1: the keys in order,
  version 3, the eleven rules in order across `rules` and `not_evaluated`,
  which is empty or the eight child rules after a `children-block` hit, the
  sha256 of both documents, `base.commit`, the base config's components,
  `verdict` against the rules and the exit code, and the printed lines;
- a clean base modelled on the decompose output format, a clean case in
  flow form, and clean cases with a `#####` heading and fenced `###` and
  `####` lines inside a section, and with text before the first section;
- per rule, clean and hit cases: children-block (no frontmatter, another
  kind, `children` missing or empty, a body field, a non-integer wait, kind
  `design`, a missing key, a `component` key), unique-keys (a duplicate and
  an empty key), child-component (`components` missing, empty, holding an
  empty name or a name twice, with their exact reasons; a list of two is
  clean), known-components (`web` known at `base`, `extra` a hit, also as
  one unknown name in a list of two), depends-on-siblings, no-cycles (two
  children, a self-dependency), external-waits (a wait of 0; positive waits
  are clean), child-sections (a child without a section, a section for an
  unknown key, a child with two sections, a fenced section heading, no
  `## Children`), section-layout (a missing subsection, subsections out of
  order, an empty criteria list, text before `#### Problem`) and coverage
  (a missing row, an empty `Covered by` cell, bullet-only criteria, no
  criteria section, no Coverage table; a reworded row, `N)` criteria and a
  decoy section under `## Comments` are clean) and related-questions (a
  duplicate row with no question, or named only by an assumption, a
  recommended question or as `#123`, each unquestioned row named in order,
  and the rule read beside an empty children list; a contradicts row its
  must_decide question names, `related: []`, rows that do not stop and a
  frontmatter that does not read are clean);
- unusable input exits 2 and leaves no verdict, even a stale one: bad
  arguments, a missing, unreadable or non-UTF-8 document, a base ref that
  does not resolve, no config at the base, `components` not a mapping and
  an MSW_RUST_BIN that is not an executable file;
- verdict errors, run without the stale verdict `Sandbox.floor` writes,
  each exit 2 with exactly one stderr line: a verdict path that is a
  directory, and read-only outputs with a stale verdict, are
  `floor.py: cannot delete the stale verdict
  .mintswarm/job/outputs/floor.json`, the directory kept empty and the
  stale verdict's bytes unchanged; read-only outputs without one are
  `floor.py: cannot write the verdict .mintswarm/job/outputs/floor.json`,
  with no verdict; none leaves a `.floor.*` file, and the read-only cases
  are skipped as root;
- plan floor load, in-process: with PLAN_FLOOR at a sandbox file that
  raises a RuntimeError, load_plan_floor raises the floor's InputError
  with exactly `cannot load the plan floor <resolved path>`, without the
  exception's text;
- crash line, in-process: with VERDICT in the sandbox and `floor`
  raising a RuntimeError, main returns 2 and prints exactly
  `floor.py: internal error: unexpected RuntimeError`, without the
  exception's text;
- source: floor.py's source holds none of the EXCEPTION_TEXT patterns of
  plan-approval/selftest.py, so no exception's text or program's error
  output reaches what it prints;
- no `__pycache__` is left next to either floor.
"""

import ast
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
FLOOR = HERE / "floor.py"
PLAN_FLOOR_DIR = HERE.parent / "plan-approval"
CONFIG_PATH = ".mintswarm/config.yaml"
VERDICT = Path(".mintswarm/job/outputs/floor.json")
RULES = [
    "children-block",
    "unique-keys",
    "child-component",
    "known-components",
    "depends-on-siblings",
    "no-cycles",
    "external-waits",
    "child-sections",
    "section-layout",
    "coverage",
    "related-questions",
]
CHILD_RULES = RULES[1:9]
NOT_A_DECOMPOSITION = "the decomposition: its frontmatter does not read as a decomposition"
NO_CHILDREN = "the decomposition: 'children' is empty"
LAYOUT = "['Problem', 'Suggested approach', 'Non-goals', 'Acceptance criteria']"
VERDICT_KEYS = [
    "tool",
    "version",
    "decomposition",
    "issue_document",
    "base",
    "config",
    "components",
    "verdict",
    "rules",
    "not_evaluated",
]
BASE_COMPONENTS = ["agents", "docs", "web"]


def config_yaml(components: list, comment: str = "") -> bytes:
    lines = [f"# {comment}"] if comment else []
    lines += ["version: 1", "components:"]
    for name in components:
        lines += [f"  {name}:", "    paths:", f'      - "{name}/**"']
    lines += ["gates:", "  run: []"]
    return ("\n".join(lines) + "\n").encode("utf-8")


CHILDREN = """children:
  - key: floor
    kind: implementation
    title: "Decomposition floor"
    components: [agents]
    depends_on: []
    external_waits: [859]
  - key: decision
    kind: implementation
    title: "Decision"
    components: [web, docs]
    depends_on: [floor]
  - key: rollout
    kind: plan
    title: "Rollout"
    depends_on:
      - floor
      - decision
"""
KEYS = ["floor", "decision", "rollout"]
COVERAGE = [
    "| 1. The floor writes a verdict | `floor` |",
    "| 2. The decision reads it | `decision` |",
    "| 3. It rolls out | `rollout` |",
]


def child_yaml(children: list) -> str:
    """A `children` key from dicts; values in flow form, which is yaml."""
    out = ["children:"]
    for child in children:
        first = True
        for key, value in child.items():
            out.append(f"{'  - ' if first else '    '}{key}: {json.dumps(value)}")
            first = False
    return "\n".join(out) + "\n"


def child(key: str, kind="implementation", components=("agents",), depends_on=None, **extra) -> dict:
    c = {"key": key, "kind": kind, "title": f"Child {key}", "components": components, "depends_on": depends_on or []}
    if isinstance(components, tuple):
        c["components"] = list(components)
    for name, value in list(c.items()):
        if value is DROP:
            del c[name]
    c.update(extra)
    return c


DROP = object()


def body(key: str) -> str:
    """The body section of the child key, with every subsection."""
    return (
        f"### {key}\n\n#### Problem\n\nIt is needed.\n\n#### Suggested approach\n\n- Do it.\n\n"
        "#### Non-goals\n\n- Nothing else.\n\n#### Acceptance criteria\n\n1. It is done.\n2. It is checked.\n\n"
    )


def bodies(keys: list) -> str:
    return "".join(body(key) for key in keys)


def document(children: str = CHILDREN, sections: str = None, coverage: list = None) -> str:
    """A decomposition with the frontmatter data children, the `## Children` body sections and the coverage rows."""
    rows = COVERAGE if coverage is None else coverage
    sections = bodies(KEYS) if sections is None else sections
    return (
        '---\nstatus: complete\nartefact: decomposition\nquestions: []\nreason: ""\n'
        + children
        + "---\n# Decomposition: An example\n\nThree children.\n\n## Approach\n\nSplit it.\n\n## Children\n\n"
        + sections
        + "## Coverage\n\n| Acceptance criterion of the issue | Covered by |\n| --- | --- |\n"
        + "".join(row + "\n" for row in rows)
        + "\n## Order\n\nfloor, then decision, then rollout.\n"
    )


def decomposition(children: list) -> str:
    """A decomposition of the child dicts, each with its body section."""
    return document(child_yaml(children), bodies([c["key"] for c in children if "key" in c]))


CRITERIA = (
    "1. The floor writes a verdict.\n2. The decision reads it,\n   wrapped onto a second line.\n3. It rolls out.\n"
)


def issue_document(criteria: str = CRITERIA, heading: str = "## Acceptance criteria") -> str:
    section = f"{heading}\n\n{criteria}\n" if heading else ""
    return (
        "# An example\n\n- **Issue:** #9\n- **Kind:** plan\n\n## Problem\n\nIt is needed.\n\n"
        + section
        + "## Comments\n\n## Acceptance criteria\n\n4. A decoy criterion in a comment.\n"
    )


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
                "GIT_AUTHOR_NAME": "floor selftest",
                "GIT_AUTHOR_EMAIL": "selftest@example.invalid",
                "GIT_COMMITTER_NAME": "floor selftest",
                "GIT_COMMITTER_EMAIL": "selftest@example.invalid",
                "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
                "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
                "PYTHONDONTWRITEBYTECODE": "1",
            }
        )
        store_tmp = tmp / "tmpdir"
        store_tmp.mkdir()
        env["TMPDIR"] = str(store_tmp)
        self.env = env
        self.repo.mkdir()
        self.cases.mkdir()
        self.git("init", "-q", "-b", "master")
        self.counter = 0
        self.commits = {}

    def git(self, *args: str) -> str:
        proc = subprocess.run(["git", *args], cwd=self.repo, env=self.env, capture_output=True, text=True)
        if proc.returncode != 0:
            raise RuntimeError(f"git {' '.join(args)} failed: {proc.stderr.strip()}")
        return proc.stdout.strip()

    def commit_config(self, data: bytes, message: str) -> str:
        path = self.repo / CONFIG_PATH
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        self.git("add", CONFIG_PATH)
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD")

    def build(self) -> None:
        self.git("commit", "-q", "--allow-empty", "-m", "noconfig")
        self.commits["noconfig"] = self.git("rev-parse", "HEAD")
        self.commits["base"] = self.commit_config(config_yaml(BASE_COMPONENTS), "base")
        self.git("tag", "base")
        self.git("checkout", "-q", "-b", "badcomponents")
        bad = b"version: 1\ncomponents:\n  - agents\n  - docs\n"
        self.commits["badcomponents"] = self.commit_config(bad, "components as a list")
        self.git("checkout", "-q", "master")
        self.commits["head"] = self.commit_config(config_yaml(["agents", "docs", "extra"]), "head")
        (self.repo / CONFIG_PATH).write_bytes(config_yaml(["agents", "docs", "extra"], "uncommitted"))

    def write(self, name: str, content) -> str:
        self.counter += 1
        rel = f"cases/{self.counter:03d}-{name.replace(' ', '-').replace('/', '_')[:40]}.md"
        data = content.encode("utf-8") if isinstance(content, str) else content
        (self.repo / rel).write_bytes(data)
        return rel

    def floor(self, args: list, env: dict = None):
        stale = self.repo / VERDICT
        stale.parent.mkdir(parents=True, exist_ok=True)
        stale.write_text('{"stale": true}\n', encoding="utf-8")
        proc = subprocess.run(
            [sys.executable, str(FLOOR), *args], cwd=self.repo, env=env or self.env, capture_output=True, text=True
        )
        verdict = None
        if stale.exists():
            try:
                verdict = json.loads(stale.read_text(encoding="utf-8"))
            except ValueError:
                verdict = "unparsable"
        return proc, verdict


def sha256(sb: Sandbox, rel: str) -> str:
    return hashlib.sha256((sb.repo / rel).read_bytes()).hexdigest()


def check_shape(sb: Sandbox, name: str, proc, verdict, dec: str, issue: str, ref: str) -> bool:
    problems = []
    if not isinstance(verdict, dict):
        return T.check(f"{name}: verdict shape", False, f"no verdict (exit {proc.returncode}): {proc.stderr.strip()}")
    if list(verdict) != VERDICT_KEYS:
        problems.append(f"keys {list(verdict)}")
    if verdict.get("tool") != "mintswarm-decomposition-floor" or verdict.get("version") != 3:
        problems.append("tool or version")
    if verdict.get("decomposition") != {"path": dec, "sha256": sha256(sb, dec)}:
        problems.append("decomposition binding")
    if verdict.get("issue_document") != {"path": issue, "sha256": sha256(sb, issue)}:
        problems.append("issue document binding")
    if verdict.get("base") != {"ref": ref, "commit": sb.git("rev-parse", f"{ref}^{{commit}}")}:
        problems.append(f"base {verdict.get('base')}")
    if verdict.get("config") != CONFIG_PATH or verdict.get("components") != BASE_COMPONENTS:
        problems.append(f"config or components {verdict.get('components')}")
    rules = verdict.get("rules") or []
    skipped = verdict.get("not_evaluated")
    evaluated = [r.get("rule") for r in rules]
    if (
        evaluated != [rule for rule in RULES if rule not in (skipped or [])]
        or sorted(evaluated + (skipped or []), key=lambda rule: RULES.index(rule) if rule in RULES else -1) != RULES
    ):
        problems.append(f"rule order {[r.get('rule') for r in rules]} + {skipped}")
    if skipped not in ([], CHILD_RULES):
        problems.append(f"not_evaluated {skipped}")
    for r in rules:
        if list(r) != ["rule", "result", "reasons"] or r["result"] not in ("clean", "hit"):
            problems.append(f"rule entry {r}")
        elif (r["result"] == "hit") != bool(r["reasons"]):
            problems.append(f"{r['rule']}: result against reasons")
    hit = any(r.get("result") == "hit" for r in rules)
    if verdict.get("verdict") != ("hit" if hit else "clean") or proc.returncode != (1 if hit else 0):
        problems.append(f"verdict {verdict.get('verdict')} with exit {proc.returncode}")
    expected = []
    for r in rules:
        line = f"{r.get('result', ''):7} {r.get('rule')}"
        if r.get("reasons"):
            line += f": {r['reasons'][0]}"
        expected.append(line)
    expected.append(f"floor: {verdict.get('verdict')}")
    if proc.stdout.splitlines() != expected:
        problems.append(f"printed {proc.stdout.splitlines()}")
    return T.check(f"{name}: verdict shape", not problems, "; ".join(problems))


def case(
    sb: Sandbox, name: str, dec_text: str, hits=(), skipped=False, issue_text: str = None, contains=None, exact=None
):
    """Run the floor and check that exactly the rules in hits are hits; exact maps rules to their exact reasons."""
    dec = sb.write(name, dec_text)
    issue = sb.write(f"{name} issue", issue_document() if issue_text is None else issue_text)
    proc, verdict = sb.floor(["--decomposition", dec, "--issue-document", issue, "--base", "base"])
    if not check_shape(sb, name, proc, verdict, dec, issue, "base"):
        return
    results = {r["rule"]: r["result"] for r in verdict["rules"]}
    wanted = {rule: "hit" if rule in hits else "clean" for rule in RULES if not (skipped and rule in CHILD_RULES)}
    T.check(f"{name}: results", results == wanted, f"got {results}, wanted {wanted}")
    T.check(f"{name}: child rules skipped", (verdict["not_evaluated"] == CHILD_RULES) == skipped)
    if contains:
        reasons = [reason for r in verdict["rules"] for reason in r["reasons"]]
        T.check(f"{name}: reason names {contains!r}", any(contains in r for r in reasons), f"reasons {reasons}")
    for rule, wanted_reasons in (exact or {}).items():
        got = [r["reasons"] for r in verdict["rules"] if r["rule"] == rule]
        T.check(f"{name}: {rule} reasons", got == [wanted_reasons], f"reasons {got}, wanted {wanted_reasons}")


def check_clean(sb: Sandbox) -> None:
    case(sb, "clean base", document())
    case(sb, "clean flow-form children", decomposition([child("a"), child("b", depends_on=["a"])]))
    deeper = body("floor").replace("- Do it.\n", "- Do it.\n\n##### Detail\n\n```text\n### decoy\n#### Problem\n```\n")
    case(sb, "deeper and fenced headings", document(sections=deeper + bodies(KEYS[1:])))
    case(sb, "text before the first section", document(sections="Three children follow.\n\n" + bodies(KEYS)))


def check_children_block(sb: Sandbox) -> None:
    def hit(name, text, reason=NOT_A_DECOMPOSITION):
        case(sb, name, text, ["children-block"], skipped=True, exact={"children-block": [reason]})

    hit("no frontmatter", document().split("---\n", 2)[2])
    hit("another kind", document().replace("artefact: decomposition", "artefact: plan"))
    hit("children missing", document(children=""))
    hit("children empty", document(children="children: []\n"), NO_CHILDREN)
    hit("a body field", decomposition([child("a", problem="A body")]))
    hit("a non-integer wait", decomposition([child("a", external_waits=["x"])]))
    hit("kind design", decomposition([child("a", kind="design")]))
    hit("missing key", decomposition([child("a"), child(DROP)]))
    hit("a component key", decomposition([child("a", components=DROP, component="agents")]))


def check_child_rules(sb: Sandbox) -> None:
    needs = "child 'a': an implementation child needs a non-empty 'components' list of names"
    case(
        sb,
        "duplicate key",
        decomposition([child("a"), child("a")]),
        ["unique-keys", "child-sections"],
        exact={"unique-keys": ["the key 'a' is used by more than one child"]},
    )
    case(
        sb,
        "empty key",
        document(child_yaml([child("a"), child("")]), bodies(["a"])),
        ["unique-keys", "child-sections"],
        exact={"unique-keys": ["child 2: the key is empty"]},
    )
    case(sb, "plan child", decomposition([child("a"), child("b", kind="plan", components=DROP)]))
    case(
        sb,
        "components missing",
        decomposition([child("a", components=DROP)]),
        ["child-component"],
        exact={"child-component": [needs]},
    )
    case(
        sb,
        "components empty",
        decomposition([child("a", components=[])]),
        ["child-component"],
        exact={"child-component": [needs]},
    )
    case(
        sb,
        "components holding an empty name",
        decomposition([child("a", components=["agents", ""])]),
        ["child-component", "known-components"],
        exact={"child-component": [needs], "known-components": ["child 'a': component '' is not in the base config"]},
    )
    case(
        sb,
        "a name twice",
        decomposition([child("a", components=["agents", "docs", "agents"])]),
        ["child-component"],
        exact={"child-component": ["child 'a': components names 'agents' twice"]},
    )
    case(sb, "components list of two", decomposition([child("a", components=["agents", "docs"])]))
    case(sb, "component web known at base", decomposition([child("a", components=["web"])]))
    case(
        sb,
        "component extra unknown at base",
        decomposition([child("a", components=["extra"])]),
        ["known-components"],
        contains="extra",
    )
    case(
        sb,
        "one unknown name in a list of two",
        decomposition([child("a", components=["agents", "extra"])]),
        ["known-components"],
        exact={"known-components": ["child 'a': component 'extra' is not in the base config"]},
    )
    case(
        sb,
        "plan child with unknown component",
        decomposition([child("a", kind="plan", components=["nope"])]),
        ["known-components"],
    )


def check_dependencies(sb: Sandbox) -> None:
    deps = [child("a"), child("b", depends_on=["a"]), child("c", depends_on=["a", "b"])]
    case(sb, "diamond dependencies", decomposition(deps))
    case(
        sb,
        "non-sibling depends_on",
        decomposition([child("a"), child("b", depends_on=["zzz"])]),
        ["depends-on-siblings"],
        exact={"depends-on-siblings": ["child 'b': depends_on names 'zzz', which is not a sibling"]},
    )
    case(
        sb,
        "two-child cycle",
        decomposition([child("a", depends_on=["b"]), child("b", depends_on=["a"])]),
        ["no-cycles"],
        exact={"no-cycles": ["the dependencies form a cycle: a, b, a"]},
    )
    case(
        sb,
        "self-dependency",
        decomposition([child("a"), child("b", depends_on=["b"])]),
        ["no-cycles"],
        exact={"no-cycles": ["the dependencies form a cycle: b, b"]},
    )


def check_external_waits(sb: Sandbox) -> None:
    case(sb, "positive waits", decomposition([child("a", external_waits=[1, 859])]))
    case(
        sb,
        "a zero wait",
        decomposition([child("a", external_waits=[859, 0])]),
        ["external-waits"],
        exact={"external-waits": ["child 'a': external wait 0 is not a positive issue number"]},
    )


def check_sections(sb: Sandbox) -> None:
    def hit(name, sections, reason, text=None):
        text = document(sections=sections) if text is None else text
        case(sb, name, text, ["child-sections"], exact={"child-sections": [reason]})

    hit(
        "a child without a section",
        bodies(["floor", "rollout"]),
        "child 'decision': no '### decision' section under '## Children'",
    )
    hit(
        "a section for an unknown key",
        bodies(KEYS + ["extra"]),
        "the decomposition: '### extra' under '## Children' names no child",
    )
    hit(
        "a child with two sections",
        bodies(["floor", "decision", "floor", "rollout"]),
        "child 'floor': 2 '### floor' sections under '## Children'",
    )
    hit(
        "a fenced section heading",
        bodies(["floor", "decision"]) + "```markdown\n" + body("rollout") + "```\n\n",
        "child 'rollout': no '### rollout' section under '## Children'",
    )
    hit(
        "no children section",
        None,
        "the decomposition: no '## Children' section",
        text=document().replace("## Children\n", "## Kids\n"),
    )


def check_layout(sb: Sandbox) -> None:
    def hit(name, floor, reason):
        case(
            sb,
            name,
            document(sections=floor + bodies(KEYS[1:])),
            ["section-layout"],
            exact={"section-layout": [reason]},
        )

    hit(
        "a missing subsection",
        body("floor").replace("#### Non-goals\n\n- Nothing else.\n\n", ""),
        f"child 'floor': its '####' subsections are ['Problem', 'Suggested approach', 'Acceptance criteria'], "
        f"not {LAYOUT}",
    )
    hit(
        "subsections out of order",
        "### floor\n\n#### Suggested approach\n\n- Do it.\n\n#### Problem\n\nIt is needed.\n\n"
        "#### Non-goals\n\n- None.\n\n#### Acceptance criteria\n\n1. It is done.\n\n",
        f"child 'floor': its '####' subsections are ['Suggested approach', 'Problem', 'Non-goals', "
        f"'Acceptance criteria'], not {LAYOUT}",
    )
    hit(
        "an empty criteria list",
        body("floor").replace("1. It is done.\n2. It is checked.\n", "- It is done.\n"),
        "child 'floor': '#### Acceptance criteria' holds no numbered item",
    )
    hit(
        "text before problem",
        body("floor").replace("### floor\n\n", "### floor\n\nA stray line.\n\n"),
        "child 'floor': text before '#### Problem'",
    )


def check_coverage(sb: Sandbox) -> None:
    hit = ["coverage"]
    case(sb, "missing coverage row", document(coverage=COVERAGE[:2]), hit, contains="criterion 3")
    rows = COVERAGE[:2] + ["| 3. It rolls out |  |"]
    case(sb, "empty covered-by cell", document(coverage=rows), hit, contains="criterion 3")
    reworded = ["| 1. A verdict is written | `floor` |", "| 2) Read by the decision | `decision` |", COVERAGE[2]]
    case(sb, "reworded rows", document(coverage=reworded))
    paren = CRITERIA.replace("1.", "1)").replace("2.", "2)").replace("3.", "3)")
    case(sb, "criteria in N) form", document(), issue_text=issue_document(paren))
    case(sb, "bullet criteria", document(), hit, issue_text=issue_document("- one\n- two\n"))
    case(sb, "no criteria section", document(), hit, issue_text=issue_document(heading=""))
    case(sb, "row 10 does not cover 1", document(coverage=["| 10. x | a |"] + COVERAGE[1:]), hit)
    no_table = document().replace("| Acceptance criterion of the issue | Covered by |\n| --- | --- |\n", "")
    case(sb, "no coverage table header", no_table, hit)
    no_section = document().replace("## Coverage\n", "## Mapping\n")
    case(sb, "no coverage section", no_section, hit)


def yes_no_lines(kind: str) -> str:
    """The YAML lines of the `yes` and `no` options of a generated `yes_no` question of `kind`, rated with `yes`
    selected and followed by a recommendation giving its reason when the kind needs one, unrated otherwise."""
    if kind == "must_decide":
        return (
            "    options:\n"
            '      - {id: "yes", label: "Yes", consequence: A case.}\n'
            '      - {id: "no", label: "No", consequence: Another case.}\n'
        )
    return (
        "    options:\n"
        '      - {id: "yes", label: "Yes", consequence: A case., recommended: 80, selected: true}\n'
        '      - {id: "no", label: "No", consequence: Another case., recommended: 20}\n'
        "    recommendation: {reason: A case.}\n"
    )


def related_document(questions: list, related: str, children: str = CHILDREN) -> str:
    """A decomposition whose header holds questions, each a (kind, question) pair, and the related lines."""
    header = "questions: []\n" if not questions else "questions:\n"
    for i, (kind, question) in enumerate(questions, 1):
        header += f"  - id: q{i}\n    kind: {kind}\n    question: {json.dumps(question)}\n"
        header += "    why: A case.\n    shape: yes_no\n"
        header += yes_no_lines(kind)
    status = "complete" if all(kind == "assumption" for kind, _ in questions) else "needs_input"
    return (
        document(children=children + related + "\n")
        .replace("status: complete\n", f"status: {status}\n", 1)
        .replace("questions: []\n", header, 1)
    )


DUPLICATE = 'related:\n  - {item: "#12", relation: duplicate, evidence: Both ask for it.}'


def check_related(sb: Sandbox) -> None:
    hit = ["related-questions"]
    unnamed = ["the decomposition: duplicate #12: no must_decide question names it"]
    for label, questions in (
        ("no question", []),
        ("an assumption", [("assumption", "Is #12 the same change?")]),
        ("a recommended question", [("recommended", "Is #12 the same change?")]),
        ("a question naming #123", [("must_decide", "Is #123 the same change?")]),
    ):
        case(
            sb,
            f"duplicate row with {label}",
            related_document(questions, DUPLICATE),
            hit,
            exact={"related-questions": unnamed},
        )
    case(
        sb,
        "contradicts row with its question",
        related_document(
            [("must_decide", "Does this undo (#12)?")],
            'related:\n  - {item: "#12", relation: contradicts, evidence: It undoes it.}',
        ),
    )
    case(
        sb,
        "unquestioned rows in order",
        related_document(
            [("must_decide", "Is #13 still wanted?")],
            'related:\n  - {item: "owner/repo#4", relation: contradicts, evidence: E.}\n'
            '  - {item: "#5", relation: overlaps, evidence: E.}\n'
            '  - {item: "#13", relation: duplicate, evidence: E.}\n'
            '  - {item: "#12", relation: duplicate, evidence: E.}',
        ),
        hit,
        exact={
            "related-questions": [
                "the decomposition: contradicts owner/repo#4: no must_decide question names it",
                "the decomposition: duplicate #12: no must_decide question names it",
            ]
        },
    )
    case(sb, "related empty", related_document([], "related: []"))
    case(
        sb,
        "related rows that do not stop",
        related_document(
            [],
            'related:\n  - {item: "#3", relation: overlaps, evidence: E.}\n'
            '  - {item: "#4", relation: depends_on, evidence: E.}\n'
            '  - {item: "#5", relation: blocks, evidence: E.}\n'
            '  - {item: "#6", relation: supersedes, evidence: E.}',
        ),
    )
    case(
        sb,
        "duplicate row beside empty children",
        related_document([], DUPLICATE, children="children: []\n"),
        ["children-block", "related-questions"],
        skipped=True,
        exact={"children-block": [NO_CHILDREN], "related-questions": unnamed},
    )
    case(
        sb,
        "duplicate row in a frontmatter that does not read",
        related_document([], DUPLICATE).replace('reason: ""\n', 'reason: ""\nunknown: 1\n', 1),
        ["children-block"],
        skipped=True,
        exact={"children-block": [NOT_A_DECOMPOSITION], "related-questions": []},
    )


def check_base_ref(sb: Sandbox) -> None:
    worktree = (sb.repo / CONFIG_PATH).read_text(encoding="utf-8")
    T.check("base ref: worktree and HEAD configs have extra, not web", "extra" in worktree and "web" not in worktree)
    T.check("base ref: the worktree config is uncommitted", sb.git("status", "--porcelain", CONFIG_PATH) != "")


def check_unusable(sb: Sandbox) -> None:
    dec = sb.write("unusable decomposition", document())
    issue = sb.write("unusable issue", issue_document())
    not_utf8 = sb.write("not utf-8", b"# Decomposition\n\n\xff\xfe\n")
    good = ["--decomposition", dec, "--issue-document", issue]
    cases = [
        ("no arguments", []),
        ("unknown argument", good + ["--base", "base", "--extra", "x"]),
        ("argument twice", good + ["--base", "base", "--base", "base"]),
        ("missing argument", good),
        ("missing value", good + ["--base"]),
        ("empty value", ["--decomposition", "", "--issue-document", issue, "--base", "base"]),
        ("value an argument name", ["--decomposition", "--base", "--issue-document", issue, "--base", "base"]),
        ("base starting with -", good + ["--base", "-HEAD"]),
        ("missing decomposition", ["--decomposition", "cases/none.md", "--issue-document", issue, "--base", "base"]),
        ("unreadable issue", ["--decomposition", dec, "--issue-document", "cases", "--base", "base"]),
        ("decomposition not UTF-8", ["--decomposition", not_utf8, "--issue-document", issue, "--base", "base"]),
        ("issue not UTF-8", ["--decomposition", dec, "--issue-document", not_utf8, "--base", "base"]),
        ("unresolvable base", good + ["--base", "no-such-ref"]),
        ("base without config", good + ["--base", sb.commits["noconfig"]]),
        ("components not a mapping", good + ["--base", sb.commits["badcomponents"]]),
    ]
    for name, args in cases:
        proc, verdict = sb.floor(args)
        T.check(
            f"unusable {name}: exit 2, no verdict",
            proc.returncode == 2 and verdict is None and len(proc.stderr.strip().splitlines()) == 1,
            f"exit {proc.returncode}, verdict {'left' if verdict is not None else 'gone'}: {proc.stderr.strip()}",
        )
    for value in (str(sb.tmp / "missing"), str(sb.tmp)):
        proc, verdict = sb.floor(good + ["--base", "base"], env=dict(sb.env, MSW_RUST_BIN=value))
        T.check(
            f"unusable MSW_RUST_BIN {Path(value).name}: exit 2, no verdict",
            proc.returncode == 2 and verdict is None and "MSW_RUST_BIN" in proc.stderr,
            f"exit {proc.returncode}: {proc.stderr.strip()}",
        )


def check_verdict_errors(sb: Sandbox) -> None:
    """The stale verdict and verdict write failures, run directly so that no stale verdict is written first."""
    args = ["--decomposition", sb.write("verdict errors", document()), "--issue-document"]
    args += [sb.write("verdict errors issue", issue_document()), "--base", "base"]
    verdict = sb.repo / VERDICT
    outputs = verdict.parent
    outputs.mkdir(parents=True, exist_ok=True)
    stale = f"floor.py: cannot delete the stale verdict {VERDICT}"
    unwritten = f"floor.py: cannot write the verdict {VERDICT}"

    def run():
        return subprocess.run(
            [sys.executable, str(FLOOR), *args], cwd=sb.repo, env=sb.env, capture_output=True, text=True
        )

    def exact_line(name: str, proc, line: str, kept: bool) -> None:
        T.check(
            f"{name}: exit 2, exactly {line!r}, no temporary verdict left",
            proc.returncode == 2 and proc.stderr.splitlines() == [line] and kept and not list(outputs.glob(".floor.*")),
            f"exit {proc.returncode}: {proc.stderr.strip()}",
        )

    verdict.unlink(missing_ok=True)
    verdict.mkdir()
    try:
        exact_line("verdict a directory", run(), stale, verdict.is_dir() and not any(verdict.iterdir()))
    finally:
        shutil.rmtree(verdict, ignore_errors=True)

    if os.geteuid() == 0:
        print("ok   verdict errors: read-only outputs skipped, running as root")
        return
    held = b'{"stale": true}\n'
    verdict.write_bytes(held)
    outputs.chmod(0o555)
    try:
        exact_line("read-only outputs, stale verdict", run(), stale, verdict.read_bytes() == held)
    finally:
        outputs.chmod(0o755)
    verdict.unlink()
    outputs.chmod(0o555)
    try:
        exact_line("read-only outputs, no stale verdict", run(), unwritten, not verdict.exists())
    finally:
        outputs.chmod(0o755)


# The text of the exception the in-process checks raise, which no line may show.
CRASH_MARKER = "third-party text that must not show"


def load_floor_module(name: str):
    """floor.py loaded in-process under `name`."""
    spec = importlib.util.spec_from_file_location(name, FLOOR)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def check_plan_floor_load(sb: Sandbox) -> None:
    """A plan floor that fails to load is the floor's InputError with a fixed line, never the failure's text."""
    module = load_floor_module("msw_decomposition_floor_load")
    broken = sb.tmp / "broken-plan-floor" / "floor.py"
    broken.parent.mkdir()
    broken.write_text(f"raise RuntimeError({CRASH_MARKER!r})\n", encoding="utf-8")
    module.PLAN_FLOOR = broken
    line = f"cannot load the plan floor {broken.resolve()}"
    try:
        module.load_plan_floor()
    except module.InputError as error:
        T.check(
            f"plan floor load: InputError {line!r}, without the exception's text",
            error.message == line and CRASH_MARKER not in error.message,
            repr(error.message),
        )
    else:
        T.check("plan floor load: InputError", False, "load_plan_floor returned")


def check_crash_line(sb: Sandbox) -> None:
    """main's catch-all prints one fixed line naming the class and returns 2; the verdict is in the sandbox."""
    module = load_floor_module("msw_decomposition_floor_crash")
    module.VERDICT = sb.tmp / "crash" / "floor.json"

    def raise_marked(*_args, **_kwargs):
        raise RuntimeError(CRASH_MARKER)

    module.floor = raise_marked
    err = io.StringIO()
    with contextlib.redirect_stderr(err):
        code = module.main([])
    line = "floor.py: internal error: unexpected RuntimeError"
    T.check(
        f"crash: floor.py prints {line!r} and returns 2, without the exception's text",
        code == 2 and err.getvalue().splitlines() == [line] and CRASH_MARKER not in err.getvalue(),
        f"returned {code}: {err.getvalue()!r}",
    )


def exception_text() -> tuple:
    """EXCEPTION_TEXT of plan-approval/selftest.py, read from its source."""
    tree = ast.parse((PLAN_FLOOR_DIR / "selftest.py").read_text(encoding="utf-8"))
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(getattr(t, "id", None) == "EXCEPTION_TEXT" for t in node.targets):
            return ast.literal_eval(node.value)
    raise RuntimeError("plan-approval/selftest.py defines no EXCEPTION_TEXT")


def check_no_exception_text_in_source() -> None:
    patterns = exception_text()
    source = FLOOR.read_text(encoding="utf-8")
    found = [pattern for pattern in patterns if re.search(pattern, source)]
    T.check(
        "source: floor.py embeds no exception text or error output",
        patterns != () and not found,
        f"found {found}",
    )


def check_no_bytecode() -> None:
    for directory in (HERE, PLAN_FLOOR_DIR):
        T.check(f"no __pycache__ in {directory.name}", not (directory / "__pycache__").exists())


def resolve_binary() -> None:
    """Makes MSW_RUST_BIN absolute for floor.py; exits 2 when it is missing or not an executable file."""
    binary = os.environ.get("MSW_RUST_BIN", "")
    if binary == "":
        print("selftest.py: MSW_RUST_BIN must name the mintswarm-runner binary", file=sys.stderr)
        sys.exit(2)
    path = Path(binary).resolve()
    if not path.is_file() or not os.access(path, os.X_OK):
        print(f"selftest.py: MSW_RUST_BIN is not an executable file: {path}", file=sys.stderr)
        sys.exit(2)
    os.environ["MSW_RUST_BIN"] = str(path)


def main() -> int:
    resolve_binary()
    if shutil.which("git") is None:
        print("selftest.py: git is not on PATH", file=sys.stderr)
        return 2
    sys.dont_write_bytecode = True
    with tempfile.TemporaryDirectory(prefix="msw-decomposition-floor-") as tmp:
        sb = Sandbox(Path(tmp))
        sb.build()
        check_clean(sb)
        check_children_block(sb)
        check_child_rules(sb)
        check_dependencies(sb)
        check_external_waits(sb)
        check_sections(sb)
        check_layout(sb)
        check_coverage(sb)
        check_related(sb)
        check_base_ref(sb)
        check_unusable(sb)
        check_verdict_errors(sb)
        check_plan_floor_load(sb)
        check_crash_line(sb)
    check_no_exception_text_in_source()
    check_no_bytecode()
    print(f"{T.passed} passed, {T.failed} failed")
    return 0 if T.failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
