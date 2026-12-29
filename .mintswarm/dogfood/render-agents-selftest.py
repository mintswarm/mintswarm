#!/usr/bin/env python3
"""Self-test for render-agents.py's fragments, run by github/selftest.sh.

    render-agents-selftest.py

Each case builds a fixture tree in a temporary directory, outside the source
tree: a copy of render-agents.py and the errors.py it loads under
.mintswarm/dogfood/, the renderer rendering the tree it sits in, stage definitions under .mintswarm/pipelines/agents/ and fragments
under .mintswarm/pipelines/fragments/. It runs the copy with -I, to write and
with --check, and compares exit codes, the rendered bytes and the error text.
The cases cover a fragment spliced at its marker, fragments appended in
`includes` order, a mix of the two, a stage without fragments or with
`includes: []`, byte-stable output, drift after a fragment changes, a .md in
the stage directory without frontmatter, which renders no agent, and each
source error: an included fragment with no file, a marker for a fragment not
included, a fragment included twice, a second marker, a fragment file no stage
includes, a fragment with frontmatter, one that is not UTF-8, `includes`
without `[ ]` and a name that is not a fragment name. Line numbers count the
stage file's lines; the messages are the Rust port's wording. Every error exits 2, names the stage or fragment
file and the fragment, and writes nothing. Three cases cover what the tool cannot read or write: a stage
that is not UTF-8, a stage that cannot be read (a directory named like one) and a directory in the way of
a rendered agent, refused by the write run as `cannot write` and by --check as `cannot read`; each prints
the tool's own line and no traceback.

Prints one line per case; exits 0 only when every case passes, 1 otherwise.
Standard library only.
"""

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
RENDERER = HERE / "render-agents.py"
SCRIPT = ".mintswarm/dogfood/render-agents.py"


class Failed(Exception):
    """A case's expectation does not hold."""


def expect(condition: bool, message: str) -> None:
    if not condition:
        raise Failed(message)


def stage(name: str, body: str, includes=None) -> str:
    line = "" if includes is None else f"includes: {includes}\n"
    return (
        "---\n"
        f"name: {name}\n"
        f"description: mintswarm {name} stage. Probes the renderer.\n"
        "capabilities: [read]\n"
        "tier: light\n"
        f"{line}"
        "---\n"
        f"{body}"
    )


def rendered(name: str, body: str, fragments=()) -> str:
    sources = " and ".join(
        [f".mintswarm/pipelines/agents/{name}.md"] + [f".mintswarm/pipelines/fragments/{p}.md" for p in fragments]
    )
    return (
        "---\n"
        f"# Generated from {sources} by {SCRIPT}; do not edit.\n"
        f"name: msw-{name}\n"
        f'description: "mintswarm {name} stage. Probes the renderer."\n'
        "tools: Read\n"
        "model: haiku\n"
        "---\n"
        f"{body}"
    )


class Fixture:
    def __init__(self, root: Path):
        self.root = root
        dogfood = root / ".mintswarm" / "dogfood"
        dogfood.mkdir(parents=True)
        shutil.copyfile(RENDERER, dogfood / "render-agents.py")
        shutil.copyfile(HERE / "errors.py", dogfood / "errors.py")
        self.script = dogfood / "render-agents.py"
        (root / ".mintswarm" / "pipelines" / "agents").mkdir(parents=True)
        (root / ".mintswarm" / "pipelines" / "fragments").mkdir(parents=True)

    def stage(self, name: str, text: str) -> None:
        self.write(f".mintswarm/pipelines/agents/{name}.md", text)

    def fragment(self, name: str, text: str) -> None:
        self.write(f".mintswarm/pipelines/fragments/{name}.md", text)

    def write(self, rel: str, text: str) -> None:
        with (self.root / rel).open("w", encoding="utf-8", newline="") as f:
            f.write(text)

    def agent(self, name: str) -> str:
        with (self.root / ".claude" / "agents" / f"msw-{name}.md").open(encoding="utf-8", newline="") as f:
            return f.read()

    def agents(self) -> list:
        target = self.root / ".claude" / "agents"
        return sorted(p.name for p in target.glob("msw-*.md")) if target.is_dir() else []

    def run(self, *args) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "-I", str(self.script), *args],
            cwd=self.root,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

    def renders(self, name: str, expected: str) -> None:
        proc = self.run()
        expect(proc.returncode == 0, f"exit {proc.returncode}: {proc.stderr}")
        got = self.agent(name)
        expect(got == expected, f"msw-{name}.md is\n{got!r}\nexpected\n{expected!r}")
        check = self.run("--check")
        expect(check.returncode == 0, f"--check after writing: exit {check.returncode}: {check.stdout}")

    def refuses(self, *fragments: str) -> None:
        for args in ([], ["--check"]):
            proc = self.run(*args)
            expect(proc.returncode == 2, f"{args or 'write'}: exit {proc.returncode}, expected 2: {proc.stderr}")
            for fragment in fragments:
                expect(fragment in proc.stderr, f"{args or 'write'}: stderr {proc.stderr!r} lacks {fragment!r}")
            expect("Traceback" not in proc.stderr, f"{args or 'write'}: a traceback on stderr: {proc.stderr!r}")
        expect(self.agents() == [], f"wrote {self.agents()} despite the error")


def case_marker(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n\n<!-- fragment: shared -->\n\n## Output\n", "[shared]"))
    f.fragment("shared", "## Shared\n\nShared text.\n\n")
    f.renders("probe", rendered("probe", "# Probe\n\n## Shared\n\nShared text.\n\n## Output\n", ["shared"]))


def case_append(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n\nBody.\n\n\n", "[second, first]"))
    f.fragment("first", "First.\n")
    f.fragment("second", "Second.")
    f.renders("probe", rendered("probe", "# Probe\n\nBody.\n\nSecond.\n\nFirst.\n", ["second", "first"]))


def case_mixed(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n<!-- fragment: late -->\nEnd.\n", "[early, late]"))
    f.fragment("early", "Early.\n")
    f.fragment("late", "Late.\n")
    f.renders("probe", rendered("probe", "# Probe\nLate.\nEnd.\n\nEarly.\n", ["early", "late"]))


def case_no_fragments(f: Fixture) -> None:
    body = "# Probe\n\nBody without fragments.\n\n"
    f.stage("plain", stage("plain", body))
    f.stage("empty", stage("empty", body, "[]"))
    f.renders("plain", rendered("plain", body))
    expect(f.agent("empty") == rendered("empty", body), "includes: [] changes the body")


def case_stable(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n<!-- fragment: shared -->\n", "[shared]"))
    f.fragment("shared", "Shared.\n")
    expect(f.run().returncode == 0, "first write failed")
    first = f.agent("probe")
    expect(f.run().returncode == 0, "second write failed")
    expect(f.agent("probe") == first, "a second write changed the bytes")


def case_fragment_drift(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n<!-- fragment: shared -->\n", "[shared]"))
    f.fragment("shared", "Shared.\n")
    expect(f.run().returncode == 0, "write failed")
    f.fragment("shared", "Changed.\n")
    proc = f.run("--check")
    expect(proc.returncode == 1, f"--check after a fragment change: exit {proc.returncode}, expected 1")
    expect("differs: .claude/agents/msw-probe.md" in proc.stdout, f"no differs: line in {proc.stdout!r}")


def case_missing_fragment(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n", "[absent]"))
    f.refuses(
        ".mintswarm/pipelines/agents/probe.md", "`absent`", ".mintswarm/pipelines/fragments/absent.md does not exist"
    )


def case_marker_not_included(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n<!-- fragment: stray -->\n", "[shared]"))
    f.fragment("shared", "Shared.\n")
    f.fragment("stray", "Stray.\n")
    f.refuses(".mintswarm/pipelines/agents/probe.md:9: marker for fragment `stray`, which is not in includes")


def case_included_twice(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n", "[shared, shared]"))
    f.fragment("shared", "Shared.\n")
    f.refuses(".mintswarm/pipelines/agents/probe.md", "fragment `shared` is included twice")


def case_second_marker(f: Fixture) -> None:
    f.stage("probe", stage("probe", "<!-- fragment: shared -->\n<!-- fragment: shared -->\n", "[shared]"))
    f.fragment("shared", "Shared.\n")
    f.refuses(".mintswarm/pipelines/agents/probe.md:9: second marker for fragment `shared`")


def case_orphan_fragment(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n"))
    f.fragment("unused", "Unused.\n")
    f.refuses(".mintswarm/pipelines/fragments/unused.md", "fragment `unused` is included by no stage")


def case_fragment_frontmatter(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n", "[shared]"))
    f.fragment("shared", "---\nname: shared\n---\nShared.\n")
    f.refuses(".mintswarm/pipelines/fragments/shared.md", "a fragment must not have frontmatter")


def case_fragment_not_utf8(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n", "[shared]"))
    (f.root / ".mintswarm/pipelines/fragments/shared.md").write_bytes(b"\xff\n")
    f.refuses(".mintswarm/pipelines/fragments/shared.md is not UTF-8")


def case_includes_not_list(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n", "shared"))
    f.fragment("shared", "Shared.\n")
    f.refuses(".mintswarm/pipelines/agents/probe.md", "includes must be a [ ] list")


def case_bad_name(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n", "[../escape]"))
    f.refuses(
        ".mintswarm/pipelines/agents/probe.md",
        "`../escape` is not a fragment name: ASCII lowercase letters, digits and `-`",
    )


def case_no_frontmatter(f: Fixture) -> None:
    body = "# Probe\n\nBody.\n"
    f.stage("probe", stage("probe", body))
    f.stage("triage", "Pack agent instructions, not a stage.\n")
    f.renders("probe", rendered("probe", body))
    expect(f.agents() == ["msw-probe.md"], f"a .md without frontmatter rendered: {f.agents()}")


def case_stage_not_utf8(f: Fixture) -> None:
    (f.root / ".mintswarm/pipelines/agents/probe.md").write_bytes(b"---\n\xff\n")
    f.refuses("probe.md: the stage definition is not UTF-8")


def case_unreadable_stage(f: Fixture) -> None:
    (f.root / ".mintswarm/pipelines/agents/probe.md").mkdir()
    f.refuses("cannot read .mintswarm/pipelines/agents/probe.md: read failed")


def case_agent_in_the_way(f: Fixture) -> None:
    f.stage("probe", stage("probe", "# Probe\n"))
    planted = f.root / ".claude" / "agents" / "msw-probe.md"
    planted.mkdir(parents=True)
    for args, line in (
        ([], "cannot write .claude/agents/msw-probe.md: a directory is in the way"),
        (["--check"], "cannot read .claude/agents/msw-probe.md: read failed"),
    ):
        proc = f.run(*args)
        mode = args or "write"
        expect(proc.returncode == 2, f"{mode}: exit {proc.returncode}, expected 2: {proc.stderr}")
        expect(line in proc.stderr, f"{mode}: stderr {proc.stderr!r} lacks {line!r}")
        expect("Traceback" not in proc.stderr, f"{mode}: a traceback on stderr: {proc.stderr!r}")
    expect(planted.is_dir(), "the planted directory was replaced")


CASES = [
    ("marker", case_marker),
    ("append", case_append),
    ("mixed", case_mixed),
    ("no-fragments", case_no_fragments),
    ("stable", case_stable),
    ("fragment-drift", case_fragment_drift),
    ("missing-fragment", case_missing_fragment),
    ("marker-not-included", case_marker_not_included),
    ("included-twice", case_included_twice),
    ("second-marker", case_second_marker),
    ("orphan-fragment", case_orphan_fragment),
    ("fragment-frontmatter", case_fragment_frontmatter),
    ("fragment-not-utf8", case_fragment_not_utf8),
    ("includes-not-list", case_includes_not_list),
    ("bad-name", case_bad_name),
    ("no-frontmatter", case_no_frontmatter),
    ("stage-not-utf8", case_stage_not_utf8),
    ("unreadable-stage", case_unreadable_stage),
    ("agent-in-the-way", case_agent_in_the_way),
]


def main() -> int:
    failures = 0
    for name, case in CASES:
        with tempfile.TemporaryDirectory(prefix="msw-render-agents-selftest.") as tmp:
            try:
                case(Fixture(Path(tmp).resolve()))
                print(f"ok   {name}")
            except Failed as exc:
                failures += 1
                print(f"FAIL {name}: {exc}")
    print(f"{failures} failure(s) in {len(CASES)} cases")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
